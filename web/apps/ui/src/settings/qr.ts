/**
 * A QR Code encoder (ISO/IEC 18004) for the pairing link: byte mode, error correction
 * level M, versions 1 to 10, with the mask chosen by the standard's penalty score. It runs
 * offline, so the pairing link never leaves the page to be drawn.
 */

/** Error correction codewords per block and block count at level M, by version. */
const ECC_PER_BLOCK = [10, 16, 26, 18, 24, 16, 18, 22, 22, 26];
const BLOCKS = [1, 1, 1, 2, 2, 4, 4, 4, 5, 5];
const MAX_VERSION = ECC_PER_BLOCK.length;
/** Level M's two format bits. */
const LEVEL_M = 0;

/** `true` is a dark module. Rows top to bottom, then columns left to right. */
export type QrMatrix = boolean[][];

/** Data and error correction modules a version holds, in bits. */
function rawModules(version: number): number {
  let result = (16 * version + 128) * version + 64;
  if (version >= 2) {
    const align = Math.floor(version / 7) + 2;
    result -= (25 * align - 10) * align - 55;
    if (version >= 7) result -= 36;
  }
  return result;
}

const dataCodewords = (version: number) =>
  Math.floor(rawModules(version) / 8) - ECC_PER_BLOCK[version - 1] * BLOCKS[version - 1];

function gfMultiply(x: number, y: number): number {
  let z = 0;
  for (let i = 7; i >= 0; i--) {
    z = (z << 1) ^ ((z >>> 7) * 0x11d);
    z ^= ((y >>> i) & 1) * x;
  }
  return z;
}

function rsDivisor(degree: number): number[] {
  const result = new Array<number>(degree).fill(0);
  result[degree - 1] = 1;
  let root = 1;
  for (let i = 0; i < degree; i++) {
    for (let j = 0; j < degree; j++) {
      result[j] = gfMultiply(result[j], root) ^ (j + 1 < degree ? result[j + 1] : 0);
    }
    root = gfMultiply(root, 0x02);
  }
  return result;
}

function rsRemainder(data: readonly number[], divisor: readonly number[]): number[] {
  const result = divisor.map(() => 0);
  for (const byte of data) {
    const factor = byte ^ (result.shift() ?? 0);
    result.push(0);
    divisor.forEach((coefficient, i) => (result[i] ^= gfMultiply(coefficient, factor)));
  }
  return result;
}

/** The byte-mode bit stream, padded to the version's data capacity. */
function dataBytes(bytes: Uint8Array, version: number): number[] {
  const bits: number[] = [];
  const push = (value: number, length: number) => {
    for (let i = length - 1; i >= 0; i--) bits.push((value >>> i) & 1);
  };
  push(0b0100, 4);
  push(bytes.length, version < 10 ? 8 : 16);
  bytes.forEach((byte) => push(byte, 8));
  const capacity = dataCodewords(version) * 8;
  push(0, Math.min(4, capacity - bits.length));
  push(0, (8 - (bits.length % 8)) % 8);
  const result: number[] = [];
  for (let i = 0; i < bits.length; i += 8) {
    result.push(bits.slice(i, i + 8).reduce((byte, bit) => (byte << 1) | bit, 0));
  }
  for (let pad = 0xec; result.length < capacity / 8; pad ^= 0xec ^ 0x11) result.push(pad);
  return result;
}

/** Splits the data into blocks, adds each block's error correction, and interleaves them. */
function codewords(data: readonly number[], version: number): number[] {
  const count = BLOCKS[version - 1];
  const ecc = ECC_PER_BLOCK[version - 1];
  const raw = Math.floor(rawModules(version) / 8);
  const shortLength = Math.floor(raw / count) - ecc;
  const longFrom = count - (raw % count);
  const divisor = rsDivisor(ecc);
  const blocks: number[][] = [];
  for (let i = 0, offset = 0; i < count; i++) {
    const length = shortLength + (i < longFrom ? 0 : 1);
    const block = data.slice(offset, offset + length);
    offset += length;
    blocks.push([...block, ...(i < longFrom ? [-1] : []), ...rsRemainder(block, divisor)]);
  }
  const result: number[] = [];
  for (let i = 0; i < blocks[0].length; i++) {
    for (const block of blocks) if (block[i] >= 0) result.push(block[i]);
  }
  return result;
}

const alignmentPositions = (version: number): number[] => {
  if (version === 1) return [];
  const count = Math.floor(version / 7) + 2;
  const step = Math.floor((version * 8 + count * 3 + 5) / (count * 4 - 4)) * 2;
  const result = [6];
  for (let position = version * 4 + 10; result.length < count; position -= step) {
    result.splice(1, 0, position);
  }
  return result;
};

/** BCH-coded bits: `data` followed by the remainder of `data << checkBits` over `poly`. */
function bch(data: number, checkBits: number, poly: number): number {
  let remainder = data;
  for (let i = 0; i < checkBits; i++) {
    remainder = (remainder << 1) ^ ((remainder >>> (checkBits - 1)) * poly);
  }
  return (data << checkBits) | remainder;
}

class Grid {
  readonly size: number;
  readonly dark: boolean[][];
  readonly fixed: boolean[][];

  constructor(readonly version: number) {
    this.size = version * 4 + 17;
    this.dark = Array.from({ length: this.size }, () => new Array<boolean>(this.size).fill(false));
    this.fixed = Array.from({ length: this.size }, () => new Array<boolean>(this.size).fill(false));
  }

  set(x: number, y: number, dark: boolean) {
    this.dark[y][x] = dark;
    this.fixed[y][x] = true;
  }

  drawFunctionPatterns() {
    for (let i = 0; i < this.size; i++) {
      this.set(6, i, i % 2 === 0);
      this.set(i, 6, i % 2 === 0);
    }
    for (const [x, y] of [[3, 3], [this.size - 4, 3], [3, this.size - 4]]) this.square(x, y, 4, [2, 4]);
    const positions = alignmentPositions(this.version);
    const last = positions.length - 1;
    positions.forEach((x, i) =>
      positions.forEach((y, j) => {
        const corner = (i === 0 && j === 0) || (i === 0 && j === last) || (i === last && j === 0);
        if (!corner) this.square(x, y, 2, [1]);
      }),
    );
    this.drawFormat(0);
    this.drawVersion();
  }

  /** A finder or alignment pattern: dark except the rings at `light` distances. */
  private square(cx: number, cy: number, radius: number, light: number[]) {
    for (let y = Math.max(0, cy - radius); y <= Math.min(this.size - 1, cy + radius); y++) {
      for (let x = Math.max(0, cx - radius); x <= Math.min(this.size - 1, cx + radius); x++) {
        this.set(x, y, !light.includes(Math.max(Math.abs(x - cx), Math.abs(y - cy))));
      }
    }
  }

  drawFormat(mask: number) {
    const bits = bch((LEVEL_M << 3) | mask, 10, 0x537) ^ 0x5412;
    const bit = (i: number) => ((bits >>> i) & 1) !== 0;
    for (let i = 0; i <= 5; i++) this.set(8, i, bit(i));
    this.set(8, 7, bit(6));
    this.set(8, 8, bit(7));
    this.set(7, 8, bit(8));
    for (let i = 9; i < 15; i++) this.set(14 - i, 8, bit(i));
    for (let i = 0; i < 8; i++) this.set(this.size - 1 - i, 8, bit(i));
    for (let i = 8; i < 15; i++) this.set(8, this.size - 15 + i, bit(i));
    this.set(8, this.size - 8, true);
  }

  private drawVersion() {
    if (this.version < 7) return;
    const bits = bch(this.version, 12, 0x1f25);
    for (let i = 0; i < 18; i++) {
      const dark = ((bits >>> i) & 1) !== 0;
      const [a, b] = [this.size - 11 + (i % 3), Math.floor(i / 3)];
      this.set(a, b, dark);
      this.set(b, a, dark);
    }
  }

  /** Places the codewords in the two-column zigzag, skipping function modules. */
  drawCodewords(data: readonly number[]) {
    let i = 0;
    for (let right = this.size - 1; right >= 1; right -= 2) {
      if (right === 6) right = 5;
      for (let vertical = 0; vertical < this.size; vertical++) {
        for (let j = 0; j < 2; j++) {
          const x = right - j;
          const upward = ((right + 1) & 2) === 0;
          const y = upward ? this.size - 1 - vertical : vertical;
          if (this.fixed[y][x] || i >= data.length * 8) continue;
          this.dark[y][x] = ((data[i >>> 3] >>> (7 - (i & 7))) & 1) !== 0;
          i++;
        }
      }
    }
  }

  applyMask(mask: number) {
    const rules = [
      (x: number, y: number) => (x + y) % 2 === 0,
      (_x: number, y: number) => y % 2 === 0,
      (x: number) => x % 3 === 0,
      (x: number, y: number) => (x + y) % 3 === 0,
      (x: number, y: number) => (Math.floor(x / 3) + Math.floor(y / 2)) % 2 === 0,
      (x: number, y: number) => ((x * y) % 2) + ((x * y) % 3) === 0,
      (x: number, y: number) => (((x * y) % 2) + ((x * y) % 3)) % 2 === 0,
      (x: number, y: number) => (((x + y) % 2) + ((x * y) % 3)) % 2 === 0,
    ];
    for (let y = 0; y < this.size; y++) {
      for (let x = 0; x < this.size; x++) {
        if (!this.fixed[y][x] && rules[mask](x, y)) this.dark[y][x] = !this.dark[y][x];
      }
    }
  }
}

/** Run lengths, light first, with the light border beyond each end counted as `line.length`. */
function runs(line: readonly boolean[]): number[] {
  const result: number[] = [];
  let current = false;
  let length = line.length;
  for (const dark of line) {
    if (dark === current) {
      length++;
      continue;
    }
    result.push(length);
    current = dark;
    length = 1;
  }
  if (current) result.push(length, line.length);
  else result.push(length + line.length);
  return result;
}

/** Penalty for one row or column: runs of five or more, and finder-like 1:1:3:1:1 patterns. */
function linePenalty(line: readonly boolean[]): number {
  const lengths = runs(line);
  let penalty = 0;
  lengths.forEach((length, i) => {
    const real = length - (i === 0 || i === lengths.length - 1 ? line.length : 0);
    if (real >= 5) penalty += real - 2;
  });
  for (let d = 1; d + 5 < lengths.length; d += 2) {
    const n = lengths[d];
    const core = [1, 3, 1, 1].every((scale, i) => lengths[d + 1 + i] === n * scale);
    if (!core) continue;
    const [before, after] = [lengths[d - 1], lengths[d + 5]];
    penalty += 40 * (Number(before >= n * 4 && after >= n) + Number(after >= n * 4 && before >= n));
  }
  return penalty;
}

/** The standard's four penalty rules; the lowest-scoring mask is used. */
export function penalty(matrix: QrMatrix): number {
  const size = matrix.length;
  let total = 0;
  for (let i = 0; i < size; i++) {
    total += linePenalty(matrix[i]);
    total += linePenalty(matrix.map((row) => row[i]));
  }
  let dark = 0;
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      if (matrix[y][x]) dark++;
      const square = y + 1 < size && x + 1 < size;
      const same = (dx: number, dy: number) => matrix[y + dy][x + dx] === matrix[y][x];
      if (square && same(1, 0) && same(0, 1) && same(1, 1)) total += 3;
    }
  }
  const area = size * size;
  total += (Math.ceil(Math.abs(dark * 20 - area * 10) / area) - 1) * 10;
  return total;
}

/**
 * Encodes `text` as UTF-8 in the smallest version that holds it. `mask` fixes the mask
 * pattern (0 to 7) instead of choosing the one with the lowest penalty.
 */
export function encodeQr(text: string, mask?: number): QrMatrix {
  const bytes = new TextEncoder().encode(text);
  let version = 1;
  while (version <= MAX_VERSION && dataCodewords(version) * 8 < 4 + (version < 10 ? 8 : 16) + bytes.length * 8) {
    version++;
  }
  if (version > MAX_VERSION) throw new RangeError("Text is too long for this QR encoder");
  const grid = new Grid(version);
  grid.drawFunctionPatterns();
  grid.drawCodewords(codewords(dataBytes(bytes, version), version));
  const candidates = mask === undefined ? [0, 1, 2, 3, 4, 5, 6, 7] : [mask];
  let best: { matrix: QrMatrix; score: number } | null = null;
  for (const candidate of candidates) {
    grid.applyMask(candidate);
    grid.drawFormat(candidate);
    const matrix = grid.dark.map((row) => [...row]);
    const score = penalty(matrix);
    if (!best || score < best.score) best = { matrix, score };
    grid.applyMask(candidate);
  }
  return (best as { matrix: QrMatrix }).matrix;
}

/** An SVG path, one unit per module, with a four-module quiet zone. */
export function qrPath(matrix: QrMatrix): string {
  const parts: string[] = [];
  matrix.forEach((row, y) =>
    row.forEach((dark, x) => {
      if (dark) parts.push(`M${x + 4} ${y + 4}h1v1h-1z`);
    }),
  );
  return parts.join("");
}
