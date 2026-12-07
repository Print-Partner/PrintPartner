import { describe, expect, it } from "vitest";
import { PAPER, PAPER_CSS_VARIABLES } from "./paper-palette.js";

describe("paper palette", () => {
  it("maps every palette key to a --paper- custom property", () => {
    expect(Object.keys(PAPER_CSS_VARIABLES)).toEqual(Object.keys(PAPER));
    for (const cssVariable of Object.values(PAPER_CSS_VARIABLES)) {
      expect(cssVariable).toMatch(/^--paper-/);
    }
  });

  it("stays theme-independent", () => {
    // The whole point: a printed sheet must not follow the app's chrome. If a
    // paper value ever became a var(), the server export could not resolve it.
    for (const value of Object.values(PAPER)) {
      expect(value).toMatch(/^#[0-9a-f]{6}$/);
    }
  });
});
