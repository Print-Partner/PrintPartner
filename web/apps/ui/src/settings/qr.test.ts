import { describe, expect, it } from "vitest";
import { encodeQr, penalty, qrPath } from "./qr";

const URL_TEXT = "http://127.0.0.1:3001/login#pairing-code=012345";

/** `qrencode -l M -8 -m 0` (libqrencode 4) for URL_TEXT: version 4, mask 4. 1 is dark. */
const REFERENCE = [
  "111111101011111110101011101111111",
  "100000100101011000110100101000001",
  "101110100100101111100100101011101",
  "101110101111100111000010101011101",
  "101110101000010011010011101011101",
  "100000101011011101001000101000001",
  "111111101010101010101010101111111",
  "000000001101001001111110000000000",
  "100010111011100111000100111111001",
  "101011000101001111101001100001110",
  "001101110100011100100101010001010",
  "001101001001010010000111000000010",
  "101010111001010010010100001011010",
  "100100010001101001111111110101000",
  "001110101100011101101001100001110",
  "000101011011111111000111010000000",
  "111101100001110001010100011010010",
  "001011010000001100101011100001110",
  "010100110111101111000101010001010",
  "100111001001011001100100110000001",
  "101000110001011100111001011011011",
  "100101001010111011010001100101110",
  "001011100110001010110111000000110",
  "000011011000001001111101001111011",
  "111101110111111101000100111110000",
  "000000001011000111101110100010100",
  "111111101101111100101000101011010",
  "100000100010100110010011100011010",
  "101110101011110110010010111111010",
  "101110100001110000111101011011010",
  "101110100010110100101010011110000",
  "100000100101110111100110111100000",
  "111111101000001001010100101010001",
];

const rows = (matrix: boolean[][]) => matrix.map((row) => row.map((dark) => (dark ? "1" : "0")).join(""));

/** The 15 format bits read around the top-left finder, unmasked. */
function formatBits(matrix: boolean[][]): number {
  const cells: [number, number][] = [
    [8, 0], [8, 1], [8, 2], [8, 3], [8, 4], [8, 5], [8, 7], [8, 8],
    [7, 8], [5, 8], [4, 8], [3, 8], [2, 8], [1, 8], [0, 8],
  ];
  return cells.reduce((bits, [x, y], i) => bits | (Number(matrix[y][x]) << i), 0) ^ 0x5412;
}

describe("encodeQr", () => {
  it("matches the libqrencode matrix for a pairing link", () => {
    expect(rows(encodeQr(URL_TEXT))).toEqual(REFERENCE);
    expect(rows(encodeQr(URL_TEXT, 4))).toEqual(REFERENCE);
  });

  it("writes level M and the chosen mask in the format bits", () => {
    for (let mask = 0; mask < 8; mask++) {
      expect(formatBits(encodeQr(URL_TEXT, mask)) >>> 10).toBe(mask);
    }
  });

  it("picks the smallest version and the lowest-penalty mask", () => {
    expect(encodeQr("HELLO")).toHaveLength(21);
    expect(encodeQr("x".repeat(150))).toHaveLength(49);
    const chosen = penalty(encodeQr(URL_TEXT));
    for (let mask = 0; mask < 8; mask++) {
      expect(penalty(encodeQr(URL_TEXT, mask))).toBeGreaterThanOrEqual(chosen);
    }
  });

  it("refuses text longer than version 10 holds", () => {
    expect(() => encodeQr("x".repeat(300))).toThrow(RangeError);
  });

  it("draws one square per dark module inside a four-module quiet zone", () => {
    const matrix = encodeQr(URL_TEXT);
    const dark = matrix.flat().filter(Boolean).length;
    const path = qrPath(matrix);
    expect(path.match(/M/g)).toHaveLength(dark);
    expect(path.startsWith("M4 4h1v1h-1z")).toBe(true);
  });
});
