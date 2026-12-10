import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import axe from "axe-core";
import { afterEach, describe, expect, it, vi } from "vitest";
import { TravelChip } from "./TravelChip";

const here = dirname(fileURLToPath(import.meta.url));
const chipCss = readFileSync(join(here, "travel-chip.css"), "utf8");
const tokensCss = readFileSync(join(here, "tokens.css"), "utf8");
const REDUCED = "@media (prefers-reduced-motion: reduce)";

function stubReducedMotion(reduce: boolean) {
  vi.stubGlobal(
    "matchMedia",
    vi.fn((query: string) => ({
      matches: reduce && query === "(prefers-reduced-motion: reduce)",
      media: query,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    })),
  );
}

/** The text of the block that follows `selector`, up to its closing brace. */
function block(css: string, selector: string): string {
  const start = css.indexOf(`${selector} {`);
  expect(start, `${selector} in CSS`).toBeGreaterThanOrEqual(0);
  return css.slice(start, css.indexOf("\n}", start));
}

function rootDuration(name: string): number {
  const match = new RegExp(`--${name}:\\s*(\\d+)ms;`).exec(block(tokensCss, ":root"));
  expect(match, `--${name} in :root`).not.toBeNull();
  return Number(match![1]);
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("GRE-2210 travel chip", () => {
  it("renders the label and plays the full-motion travel state", () => {
    stubReducedMotion(false);
    render(<TravelChip label="Left arm" message="Moved Left arm to Plate 3" />);
    const chip = screen.getByText("Left arm");
    expect(chip.className).toBe("pp-travel-chip");
    expect(chip.dataset.motion).toBe("full");
    expect(chip.dataset.kind).toBe("travel");
  });

  it("marks a requeue so it enters from the other side", () => {
    stubReducedMotion(false);
    render(<TravelChip kind="requeue" label="Left arm" message="Requeued Left arm" />);
    expect(screen.getByText("Left arm").dataset.kind).toBe("requeue");
  });

  it("animates with a motion token of 200ms or less", () => {
    const animated = [...chipCss.matchAll(/animation:\s*(\S+)\s+var\(--([\w-]+)\)/g)];
    expect(animated.map(([, keyframes]) => keyframes)).toEqual(["pp-travel-in", "pp-requeue-in"]);
    for (const [, , token] of animated) {
      expect(token).toMatch(/^motion-duration-/);
      expect(rootDuration(token)).toBeGreaterThan(0);
      expect(rootDuration(token)).toBeLessThanOrEqual(200);
    }
  });

  it("uses only tokens defined in tokens.css", () => {
    const used = new Set([...chipCss.matchAll(/var\(--([\w-]+)\)/g)].map(([, name]) => name));
    expect(used.size).toBeGreaterThan(0);
    for (const name of used) expect(tokensCss, `--${name}`).toContain(`--${name}:`);
  });

  it("shows a 0ms flash under reduced motion", () => {
    stubReducedMotion(true);
    render(<TravelChip label="Left arm" message="Moved Left arm to Plate 3" />);
    expect(screen.getByText("Left arm").dataset.motion).toBe("reduced");
    expect(block(chipCss, '.pp-travel-chip[data-motion="reduced"]')).toContain(
      "border-color: var(--interaction-focus-ring)",
    );
    const chipReduced = block(chipCss, REDUCED);
    expect(chipReduced).toContain("animation-duration: 0ms");
    expect(chipReduced).toContain("transition-duration: 0ms");
    expect(block(tokensCss, REDUCED)).toContain("--motion-duration-slow: 0ms");
  });

  it("announces once, politely, and only when the message changes", async () => {
    vi.useFakeTimers();
    stubReducedMotion(false);
    const { rerender } = render(
      <TravelChip label="Left arm" message="Moved Left arm to Plate 3" />,
    );
    const status = screen.getByRole("status");
    expect(status.getAttribute("aria-live")).toBe("polite");
    expect(status.textContent).toBe("");
    await act(() => vi.runAllTimersAsync());
    expect(status.textContent).toBe("Moved Left arm to Plate 3");

    const observed: string[] = [];
    const observer = new MutationObserver(() => observed.push(status.textContent ?? ""));
    observer.observe(status, { childList: true, characterData: true, subtree: true });
    rerender(<TravelChip label="Left arm" message="Moved Left arm to Plate 3" />);
    await act(() => vi.runAllTimersAsync());
    await act(() => Promise.resolve());
    expect(observed).toEqual([]);

    rerender(<TravelChip kind="requeue" label="Left arm" message="Requeued Left arm" />);
    await act(() => vi.runAllTimersAsync());
    await act(() => Promise.resolve());
    observer.disconnect();
    expect(observed.at(-1)).toBe("Requeued Left arm");
    expect(screen.getAllByRole("status")).toHaveLength(1);
  });

  it.each([true, false])("has no axe violations (reduced motion %s)", async (reduce) => {
    stubReducedMotion(reduce);
    render(
      <main>
        <TravelChip label="Left arm" message="Moved Left arm to Plate 3" />
      </main>,
    );
    await waitFor(() => expect(screen.getByRole("status").textContent).not.toBe(""));
    const results = await axe.run(document.body, {
      runOnly: {
        type: "tag",
        values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"],
      },
      rules: { "color-contrast": { enabled: false } },
    });
    expect(results.violations).toEqual([]);
  });

  it("assumes full motion where matchMedia is missing", () => {
    vi.stubGlobal("matchMedia", undefined);
    render(<TravelChip label="Left arm" message="Moved Left arm to Plate 3" />);
    expect(screen.getByText("Left arm").dataset.motion).toBe("full");
  });
});
