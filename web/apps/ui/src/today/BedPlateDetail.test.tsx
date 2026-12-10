import type { CheckoffResultList, ProfileList } from "@print-partner/rust-client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import axe from "axe-core";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { MemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { buildsQuery } from "../core/builds";
import { bedsToClear } from "./beds";
import { NOT_RECORDED } from "./BedPlateDetail";
import { ClearBeds } from "./ClearBeds";

type Result = CheckoffResultList["results"][number];

const result = (id: string, printerId: string, extra: Partial<Result> = {}): Result => ({
  id,
  profile_id: 22,
  printer_id: printerId,
  integration_id: "sim-moonraker",
  filename: `${id}.gcode`,
  state: "awaiting_verify",
  host_outcome: "success",
  created_at: "2026-11-05T18:00:00.000Z",
  completed_at: "2026-11-05T19:00:00.000Z",
  applied_at: null,
  unit_count: 3,
  units: [
    { part_id: 1, unit_index: 0, part_filename: "frame.stl" },
    { part_id: 1, unit_index: 1, part_filename: "frame.stl" },
    { part_id: 2, unit_index: 0, part_filename: null },
  ],
  resolved_unit_count: 0,
  resolved_units: [],
  ...extra,
});

// A path string: jsdom replaces the global URL, which node:fs refuses.
const css = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "beds-expand.css"), "utf8");

const PRINTERS: Record<string, string> = { p1: "Voron 2.4", p2: "Trident" };

function renderBeds(results: Result[]) {
  const client = new QueryClient({
    defaultOptions: { queries: { staleTime: Infinity, retry: false } },
  });
  client.setQueryData(buildsQuery.queryKey, {
    profiles: [{ id: 22, name: "Voron kit" }],
  } as unknown as ProfileList);
  const beds = bedsToClear(results, (id) => PRINTERS[id] ?? id);
  render(
    <QueryClientProvider client={client}>
      <MemoryRouter>
        <ClearBeds
          beds={beds}
          blocking={{ printing: [], unconfirmed: [] }}
          linkNote={() => null}
          confirm={vi.fn()}
        />
      </MemoryRouter>
    </QueryClientProvider>,
  );
}

const trigger = (n: number) => screen.getByRole("button", { name: new RegExp(`^Plate ${n} · `) });

afterEach(cleanup);

describe("Beds plates expand in place", () => {
  it("names the trigger Plate N · % · printer · start to end and starts collapsed", () => {
    renderBeds([result("r1", "p1"), result("r2", "p2", { resolved_unit_count: 1 })]);
    const first = trigger(1);
    expect(first.textContent).toMatch(
      new RegExp(`^Plate 1 · 0% confirmed · Voron 2\\.4 · ${NOT_RECORDED} to .+2026`),
    );
    expect(trigger(2).textContent).toMatch(/^Plate 2 · 33% confirmed · Trident · /);
    expect(first.getAttribute("aria-expanded")).toBe("false");
    const panel = document.getElementById(first.getAttribute("aria-controls")!);
    expect(panel?.hidden).toBe(true);
  });

  it("expands on click, Enter and Space into a region labelled by its trigger", () => {
    renderBeds([result("r1", "p1")]);
    const button = trigger(1);
    fireEvent.click(button);
    expect(button.getAttribute("aria-expanded")).toBe("true");
    const region = screen.getByRole("region", { name: /^Plate 1 · / });
    expect(region.id).toBe(button.getAttribute("aria-controls"));
    expect(region.getAttribute("aria-labelledby")).toBe(button.id);

    fireEvent.keyDown(button, { key: "Enter" });
    expect(button.getAttribute("aria-expanded")).toBe("false");
    fireEvent.keyDown(button, { key: " " });
    expect(button.getAttribute("aria-expanded")).toBe("true");
    fireEvent.keyDown(button, { key: " " });
    expect(button.getAttribute("aria-expanded")).toBe("false");
  });

  it("toggles once for a held Enter or Space, ignoring key repeats", () => {
    renderBeds([result("r1", "p1")]);
    const button = trigger(1);
    fireEvent.keyDown(button, { key: "Enter" });
    fireEvent.keyDown(button, { key: "Enter", repeat: true });
    fireEvent.keyDown(button, { key: "Enter", repeat: true });
    expect(button.getAttribute("aria-expanded")).toBe("true");
    fireEvent.keyDown(button, { key: " " });
    fireEvent.keyDown(button, { key: " ", repeat: true });
    expect(button.getAttribute("aria-expanded")).toBe("false");
  });

  it("keeps one plate open: expanding plate 2 collapses plate 1", () => {
    renderBeds([result("r1", "p1"), result("r2", "p2")]);
    fireEvent.click(trigger(1));
    expect(trigger(1).getAttribute("aria-expanded")).toBe("true");
    fireEvent.keyDown(trigger(2), { key: "Enter" });
    expect(trigger(2).getAttribute("aria-expanded")).toBe("true");
    expect(trigger(1).getAttribute("aria-expanded")).toBe("false");
    expect(screen.getAllByRole("region", { name: /^Plate \d · / })).toHaveLength(1);
  });

  it("collapses on Esc and returns focus to the trigger", () => {
    renderBeds([result("r1", "p1")]);
    fireEvent.click(trigger(1));
    const region = screen.getByRole("region", { name: /^Plate 1 · / });
    const link = within(region).getByRole("link", { name: "Voron kit" });
    link.focus();
    fireEvent.keyDown(link, { key: "Escape" });
    expect(trigger(1).getAttribute("aria-expanded")).toBe("false");
    expect(document.activeElement).toBe(trigger(1));
  });

  it("shows the stored plan and plate, with Not recorded for what the core does not store", () => {
    renderBeds([result("r1", "p1", { completed_at: null })]);
    fireEvent.click(trigger(1));
    const region = screen.getByRole("region", { name: /^Plate 1 · / });
    const fact = (term: string) =>
      within(region).getByText(term, { selector: "dt" }).nextElementSibling?.textContent;
    expect(within(region).getByRole("link", { name: "Voron kit" }).getAttribute("href")).toBe(
      "/builds/22",
    );
    expect(fact("File")).toBe("r1.gcode");
    expect(fact("Parts")).toBe("2 parts");
    expect(fact("Units")).toBe("0 of 3 units confirmed or rejected");
    expect(fact("Filament")).toBe(NOT_RECORDED);
    expect(fact("Grams")).toBe(NOT_RECORDED);
    expect(fact("Started")).toBe(NOT_RECORDED);
    expect(fact("Ended")).toBe(NOT_RECORDED);
    const parts = within(region).getByRole("list", { name: "Parts on plate 1" });
    expect(
      within(parts)
        .getAllByRole("listitem")
        .map((li) => li.textContent),
    ).toEqual(["frame.stl: units 1 and 2", "Part 2: unit 1"]);
    expect(trigger(1).textContent).toBe(
      `Plate 1 · 0% confirmed · Voron 2.4 · ${NOT_RECORDED} to ${NOT_RECORDED}`,
    );
  });

  it("turns the expand motion off under prefers-reduced-motion", () => {
    const reduced = css.slice(css.indexOf("@media (prefers-reduced-motion: reduce)"));
    expect(reduced).toMatch(/transition-duration: 0ms/);
    expect(reduced).toMatch(/animation-duration: 0ms/);
    expect(css).not.toMatch(/#[0-9a-f]{3,8}\b/i);
  });

  it("has no axe violations collapsed or expanded", async () => {
    renderBeds([result("r1", "p1"), result("r2", "p2")]);
    const run = () =>
      axe.run(document.body, {
        runOnly: {
          type: "tag",
          values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"],
        },
        rules: { "color-contrast": { enabled: false } },
      });
    expect((await run()).violations).toEqual([]);
    fireEvent.click(trigger(2));
    expect((await run()).violations).toEqual([]);
  });
});
