import type { Health, ScheduleView } from "@print-partner/rust-client";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import axe from "axe-core";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { routes } from "../routes";
import { NOT_RECORDED } from "../screen/plate";
import {
  barWeight,
  blockSummary,
  filamentText,
  kindWords,
  swatchColor,
  durationText,
  partLines,
  type ScheduleBlock,
  type SchedulePrinter,
} from "./schedule";

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

const health = (farm: "on" | "off"): Health => ({
  ok: true,
  authenticated: true,
  authentication_required: true,
  capabilities: [],
  multi_user: false,
  registration_open: false,
  modules: [
    farm === "on"
      ? { module: "farm", state: "on" }
      : { module: "farm", state: "off", reason: "turned_off" },
  ],
});

const EMPTY_BLOCK: Omit<ScheduleBlock, "id" | "kind" | "ordinal"> = {
  build_name: null,
  color_hex: null,
  estimated_duration_seconds: null,
  estimated_end_at: null,
  filament_color_id: null,
  filament_label: null,
  filename: null,
  grams: null,
  grams_basis: null,
  parts: [],
  profile_id: null,
  progress_percent: null,
  started_at: null,
};

const block = (
  id: string,
  kind: ScheduleBlock["kind"],
  ordinal: number,
  extra: Partial<ScheduleBlock> = {},
): ScheduleBlock => ({ ...EMPTY_BLOCK, id, kind, ordinal, ...extra });

const ACTIVE = block("r1", "active", 0, {
  build_name: "Voron kit",
  profile_id: 22,
  filename: "frame.gcode",
  progress_percent: 42,
  started_at: "2026-11-05T17:00:00.000Z",
  estimated_end_at: "2026-11-05T19:30:00.000Z",
  estimated_duration_seconds: 9000,
  grams: 120,
  grams_basis: "estimated",
  filament_label: "Bambu PLA Basic Black",
  filament_color_id: "bambu-pla-basic-black",
  color_hex: "#1A1A1A",
  parts: [
    { part_id: 1, filename: "frame.stl", unit_indices: [0, 1] },
    { part_id: 2, filename: null, unit_indices: [0] },
  ],
});

const QUEUED = block("q1", "queued", 1, {
  build_name: "Voron kit",
  profile_id: 22,
  filename: "panels.gcode",
  estimated_duration_seconds: 3000,
});

const printer = (
  id: string,
  name: string,
  blocks: ScheduleBlock[],
  display: SchedulePrinter["state"]["display"] = "printing",
): SchedulePrinter => ({
  printer_id: id,
  printer_name: name,
  state: { execution: "printing", bed_clear: "clear", display },
  loaded_filaments: [],
  blocks,
});

const VIEW: ScheduleView = {
  generated_at: "2026-11-05T18:00:00.000Z",
  printers: [
    printer("p1", "Voron 2.4", [ACTIVE, QUEUED]),
    printer("p2", "Trident", [block("bed:p2", "bed_to_clear", 0)], "bed_to_clear"),
    printer("p3", "Micron", [], "ready"),
  ],
};

function renderSchedule({ farm = "on" as "on" | "off", view = VIEW } = {}) {
  const served = { view };
  const fetchMock = vi.fn(async (path: string) => {
    if (path === "/health") return json(health(farm));
    if (path === "/api/v2/schedule") return json(served.view);
    return json({ title: "Not Found" }, 404);
  });
  vi.stubGlobal("fetch", fetchMock);
  const router = createMemoryRouter(routes, { initialEntries: ["/schedule"] });
  const queryClient = createQueryClient();
  render(<App router={router} queryClient={queryClient} />);
  /** Serves `next` from now on and refetches the schedule, as the 30 s refresh does. */
  const refresh = async (next: ScheduleView) => {
    served.view = next;
    await act(() => queryClient.refetchQueries({ queryKey: ["core", "schedule"] }));
  };
  return { router, fetchMock, refresh };
}

const bar = (name: RegExp) => screen.findByRole("button", { name });
const voron1 = () => bar(/^Plate 1 · 42% · Voron 2\.4 · /);
const voron2 = () => bar(/^Plate 2 · Progress not recorded · Voron 2\.4 · /);
const trident1 = () => bar(/^Plate 1 · Progress not recorded · Trident · /);
const regions = () => screen.queryAllByRole("region", { name: /^Plate \d · / });

function facts(region: HTMLElement) {
  return (term: string) =>
    within(region).getByText(term, { selector: "dt" }).nextElementSibling?.textContent;
}

const wcag = () =>
  axe.run(document.body, {
    runOnly: {
      type: "tag",
      values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"],
    },
    rules: { "color-contrast": { enabled: false } },
  });

// A path string: jsdom replaces the global URL, which node:fs refuses.
const css = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "schedule.css"), "utf8");

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("schedule words", () => {
  it("draws a swatch only for a well-formed hex colour", () => {
    expect(swatchColor("#1A1A1A")).toBe("#1A1A1A");
    expect(swatchColor(" #abc ")).toBe("#abc");
    expect(swatchColor("#11223344")).toBe("#11223344");
    for (const bad of [
      null,
      "",
      "  ",
      "red",
      "#12",
      "#12345",
      "#ggg",
      "url(x)",
      "#fff; color: red",
    ]) {
      expect(swatchColor(bad)).toBeNull();
    }
  });

  it("names the filament by label, else its recorded colour, else Not recorded", () => {
    expect(filamentText(ACTIVE)).toBe("Bambu PLA Basic Black");
    expect(
      filamentText(block("x", "queued", 0, { filament_label: " ", color_hex: "#d94f30" })),
    ).toBe("#d94f30");
    expect(filamentText(block("x", "queued", 0, { color_hex: "  " }))).toBe(NOT_RECORDED);
  });

  it("says Paused for an active print on a paused printer", () => {
    const paused = { ...printer("p1", "Voron 2.4", [ACTIVE], "paused") };
    paused.state = { ...paused.state, execution: "paused" };
    expect(kindWords(paused, ACTIVE)).toBe("Paused");
    expect(kindWords(printer("p1", "Voron 2.4", [ACTIVE]), ACTIVE)).toBe("Printing");
    expect(kindWords(paused, QUEUED)).toBe("Queued");
  });

  it("treats a time of 0 as unknown, alone or beside a recorded time", () => {
    const zero = block("z", "queued", 1, { estimated_duration_seconds: 0 });
    expect(barWeight(printer("p1", "A", [zero]), zero)).toBeNull();
    const mixed = printer("p1", "A", [ACTIVE, zero]);
    expect(barWeight(mixed, zero)).toBeNull();
    expect(barWeight(mixed, ACTIVE)).toBe(100);
  });

  it("names a bar Plate N · % · printer · start to end", () => {
    const p = printer("p1", "Voron 2.4", [ACTIVE, QUEUED]);
    expect(blockSummary(p, ACTIVE)).toMatch(
      /^Plate 1 · 42% · Voron 2\.4 · Nov 5, 2026.* to Nov 5, 2026/,
    );
    expect(blockSummary(p, QUEUED)).toBe(
      `Plate 2 · Progress not recorded · Voron 2.4 · ${NOT_RECORDED} to ${NOT_RECORDED}`,
    );
  });

  it("weights bars by their share of known time and claims no width without one", () => {
    const p = printer("p1", "Voron 2.4", [ACTIVE, QUEUED, block("q2", "queued", 2)]);
    expect(barWeight(p, ACTIVE)).toBe(75);
    expect(barWeight(p, QUEUED)).toBe(25);
    expect(barWeight(p, p.blocks[2])).toBeNull();
    const unknown = printer("p2", "Trident", [
      block("q3", "queued", 0, { estimated_duration_seconds: 0 }),
    ]);
    expect(barWeight(unknown, unknown.blocks[0])).toBeNull();
  });

  it("writes durations in hours and minutes, and Not recorded for none", () => {
    expect(durationText(null)).toBe(NOT_RECORDED);
    expect(durationText(45)).toBe("45 s");
    expect(durationText(3000)).toBe("50 min");
    expect(durationText(7200)).toBe("2 h");
    expect(durationText(9000)).toBe("2 h 30 min");
  });

  it("lists each part's units counted from 1", () => {
    expect(partLines(ACTIVE).map((l) => l.text)).toEqual([
      "frame.stl: units 1 and 2",
      "Part 2: unit 1",
    ]);
    expect(
      partLines(
        block("x", "queued", 0, { parts: [{ part_id: 5, filename: "a.stl", unit_indices: [] }] }),
      )[0].text,
    ).toBe("a.stl: no units recorded");
  });
});

describe("Schedule screen (GRE-2215)", () => {
  it("is a destination: the rail links to it and G S opens it", async () => {
    renderSchedule();
    const nav = screen.getByRole("navigation", { name: "Main" });
    expect(
      within(nav)
        .getByRole("link", { name: /^Schedule/ })
        .getAttribute("aria-current"),
    ).toBe("page");
    expect(await screen.findByRole("heading", { level: 1, name: "Schedule" })).toBeTruthy();
  });

  it("shows each printer's row with active, bed to clear and queued bars, collapsed", async () => {
    renderSchedule();
    const first = await voron1();
    expect(first.getAttribute("aria-expanded")).toBe("false");
    expect(await voron2()).toBeTruthy();
    expect(await trident1()).toBeTruthy();
    const voron = screen.getByRole("list", { name: "Voron 2.4 timeline" });
    expect(
      within(voron)
        .getAllByRole("listitem")
        .map((li) => li.getAttribute("data-kind")),
    ).toEqual(["active", "queued"]);
    expect(within(voron).getAllByRole("listitem")[0].textContent).toMatch(/^Printing/);
    const trident = screen.getByRole("list", { name: "Trident timeline" });
    expect(within(trident).getByRole("listitem").textContent).toMatch(/^Bed to clear/);
    expect(screen.getByText("Nothing printing, on the bed or queued.")).toBeTruthy();
    expect(regions()).toHaveLength(0);
  });

  it("sizes bars by recorded time only", async () => {
    renderSchedule();
    const [active, queued] = within(
      await screen.findByRole("list", { name: "Voron 2.4 timeline" }),
    ).getAllByRole("listitem");
    expect(active.style.flexGrow).toBe("75");
    expect(queued.style.flexGrow).toBe("25");
    const bed = within(screen.getByRole("list", { name: "Trident timeline" })).getByRole(
      "listitem",
    );
    expect(bed.style.flexGrow).toBe("");
    expect(bed.getAttribute("data-duration")).toBe("unknown");
  });

  it("expands on click in place under the row, with no route change", async () => {
    const { router } = renderSchedule();
    const button = await voron1();
    fireEvent.click(button);
    expect(button.getAttribute("aria-expanded")).toBe("true");
    const region = screen.getByRole("region", { name: /^Plate 1 · 42% · Voron 2\.4/ });
    expect(region.id).toBe(button.getAttribute("aria-controls"));
    expect(region.getAttribute("aria-labelledby")).toBe(button.id);
    const row = screen.getByRole("region", { name: "Voron 2.4" });
    expect(row.contains(region)).toBe(true);
    expect(router.state.location.pathname).toBe("/schedule");
  });

  it("shows the plate's parts, filament, grams, times and Build link", async () => {
    renderSchedule();
    fireEvent.click(await voron1());
    const region = screen.getByRole("region", { name: /^Plate 1 · 42% · Voron/ });
    const fact = facts(region);
    expect(within(region).getByRole("link", { name: "Voron kit" }).getAttribute("href")).toBe(
      "/builds/22",
    );
    expect(fact("Status")).toBe("Printing");
    expect(fact("File")).toBe("frame.gcode");
    expect(fact("Parts")).toBe("2 parts");
    expect(fact("Filament")).toBe("Bambu PLA Basic Black");
    const swatch = region.querySelector(".pp-filament-swatch") as HTMLElement;
    expect(swatch.getAttribute("aria-hidden")).toBe("true");
    expect(swatch.style.background).toMatch(/26, 26, 26|#1a1a1a/i);
    expect(fact("Grams")).toBe("120 g (estimated)");
    expect(fact("Started")).toMatch(/2026/);
    expect(fact("Estimated end")).toMatch(/2026/);
    expect(fact("Duration")).toBe("2 h 30 min");
    const parts = within(region).getByRole("list", { name: "Parts on plate 1" });
    expect(
      within(parts)
        .getAllByRole("listitem")
        .map((li) => li.textContent),
    ).toEqual(["frame.stl: units 1 and 2", "Part 2: unit 1"]);
  });

  it("says Not recorded for every value an unrecorded block leaves null", async () => {
    renderSchedule();
    fireEvent.click(await trident1());
    const region = screen.getByRole("region", {
      name: /^Plate 1 · Progress not recorded · Trident/,
    });
    const fact = facts(region);
    for (const term of [
      "Build",
      "File",
      "Parts",
      "Filament",
      "Grams",
      "Started",
      "Estimated end",
      "Duration",
    ]) {
      expect(fact(term)).toBe(NOT_RECORDED);
    }
    expect(fact("Status")).toBe("Bed to clear");
    expect(region.querySelector(".pp-filament-swatch")).toBeNull();
    expect(within(region).queryByRole("link")).toBeNull();
    expect((await trident1()).textContent).toBe(
      `Plate 1 · Progress not recorded · Trident · ${NOT_RECORDED} to ${NOT_RECORDED}`,
    );
  });

  it("keeps one plate open across the Schedule", async () => {
    renderSchedule();
    fireEvent.click(await voron1());
    fireEvent.keyDown(await trident1(), { key: "Enter" });
    expect((await trident1()).getAttribute("aria-expanded")).toBe("true");
    expect((await voron1()).getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(await voron2());
    expect((await trident1()).getAttribute("aria-expanded")).toBe("false");
    expect(regions()).toHaveLength(1);
    expect(regions()[0].getAttribute("aria-labelledby")).toBe((await voron2()).id);
  });

  it("toggles on Enter and Space, once for a held key", async () => {
    renderSchedule();
    const button = await voron1();
    fireEvent.keyDown(button, { key: "Enter" });
    fireEvent.keyDown(button, { key: "Enter", repeat: true });
    fireEvent.keyDown(button, { key: "Enter", repeat: true });
    expect(button.getAttribute("aria-expanded")).toBe("true");
    fireEvent.keyDown(button, { key: " " });
    fireEvent.keyDown(button, { key: " ", repeat: true });
    expect(button.getAttribute("aria-expanded")).toBe("false");
  });

  it("collapses on a second activation and on Esc, returning focus to the bar", async () => {
    renderSchedule();
    const button = await voron1();
    fireEvent.click(button);
    fireEvent.click(button);
    expect(button.getAttribute("aria-expanded")).toBe("false");

    fireEvent.keyDown(button, { key: "Enter" });
    const region = screen.getByRole("region", { name: /^Plate 1 · 42% · Voron/ });
    const link = within(region).getByRole("link", { name: "Voron kit" });
    link.focus();
    fireEvent.keyDown(link, { key: "Escape" });
    expect(button.getAttribute("aria-expanded")).toBe("false");
    expect(document.activeElement).toBe(button);
    expect(regions()).toHaveLength(0);
  });

  it("turns the expand motion off under reduced motion", async () => {
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: query === "(prefers-reduced-motion: reduce)",
      media: query,
      addEventListener: () => {},
      removeEventListener: () => {},
    }));
    renderSchedule();
    await voron1();
    expect(document.querySelector(".pp-schedule")?.getAttribute("data-motion")).toBe("reduced");
    const rule = css.slice(css.indexOf('.pp-schedule[data-motion="reduced"]'));
    expect(rule).toMatch(/animation: none/);
    expect(rule).toMatch(/transition: none/);
    expect(css).not.toMatch(/#[0-9a-f]{3,8}\b/i);
  });

  it("keeps motion on when the system allows it", async () => {
    renderSchedule();
    await voron1();
    expect(document.querySelector(".pp-schedule")?.hasAttribute("data-motion")).toBe(false);
  });

  it("says the Farm module is off and does not read the schedule", async () => {
    const { fetchMock } = renderSchedule({ farm: "off" });
    expect(await screen.findByText("The Farm module is off.")).toBeTruthy();
    expect(screen.getByRole("link", { name: "See Modules in Settings" }).getAttribute("href")).toBe(
      "/settings#modules",
    );
    expect(fetchMock.mock.calls.some(([path]) => path === "/api/v2/schedule")).toBe(false);
  });

  it("shows the empty state when no printer is configured", async () => {
    renderSchedule({ view: { generated_at: VIEW.generated_at, printers: [] } });
    expect(
      await screen.findByText("No printers yet. Printers you add in Settings appear here."),
    ).toBeTruthy();
  });

  it("rotates the chevron of an expanded bar, as on a Beds plate", async () => {
    renderSchedule();
    const button = await voron1();
    const chevron = button.querySelector(".pp-plate-chevron");
    expect(chevron?.getAttribute("aria-hidden")).toBe("true");
    expect(button.closest(".pp-plate")).toBeNull();
    fireEvent.click(button);
    expect(button.matches('.pp-plate-trigger[aria-expanded="true"]')).toBe(true);
    const plateCss = readFileSync(
      join(dirname(fileURLToPath(import.meta.url)), "../screen/plate.css"),
      "utf8",
    );
    expect(plateCss).toMatch(
      /\.pp-plate-trigger\[aria-expanded="true"\] \.pp-plate-chevron \{\s*transform: rotate\(45deg\);/,
    );
  });

  it("shows the recorded colour, not Not recorded, beside a swatch with no label", async () => {
    const custom = block("q9", "queued", 0, { color_hex: "#d94f30" });
    const bad = block("q8", "queued", 1, { color_hex: "red; x" });
    renderSchedule({
      view: { ...VIEW, printers: [printer("p9", "Annex", [custom, bad], "ready")] },
    });
    fireEvent.click(await bar(/^Plate 1 · Progress not recorded · Annex/));
    let region = screen.getByRole("region", { name: /^Plate 1 · .* Annex/ });
    expect(facts(region)("Filament")).toBe("#d94f30");
    expect(region.querySelector(".pp-filament-swatch")).not.toBeNull();
    fireEvent.click(await bar(/^Plate 2 · Progress not recorded · Annex/));
    region = screen.getByRole("region", { name: /^Plate 2 · .* Annex/ });
    expect(facts(region)("Filament")).toBe("red; x");
    expect(region.querySelector(".pp-filament-swatch")).toBeNull();
  });

  it("says Paused on the bar and panel of a paused printer's print", async () => {
    const paused = printer("p1", "Voron 2.4", [ACTIVE], "paused");
    paused.state = { ...paused.state, execution: "paused" };
    renderSchedule({ view: { ...VIEW, printers: [paused] } });
    const button = await voron1();
    expect(button.closest("li")?.textContent).toMatch(/^Paused/);
    fireEvent.click(button);
    const region = screen.getByRole("region", { name: /^Plate 1 · 42% · Voron/ });
    expect(facts(region)("Status")).toBe("Paused");
  });

  it("closes a plate a refresh removes, so a later block with its ID stays closed", async () => {
    const bed = (extra: Partial<ScheduleBlock> = {}) => ({
      ...VIEW,
      printers: [
        printer("p2", "Trident", [block("bed:p2", "bed_to_clear", 0, extra)], "bed_to_clear"),
      ],
    });
    const { refresh } = renderSchedule({ view: bed() });
    fireEvent.click(await trident1());
    expect(regions()).toHaveLength(1);
    await refresh({ ...VIEW, printers: [printer("p2", "Trident", [], "ready")] });
    await waitFor(() =>
      expect(screen.getByText("Nothing printing, on the bed or queued.")).toBeTruthy(),
    );
    await refresh(bed({ filename: "later.gcode" }));
    const later = await trident1();
    expect(later.getAttribute("aria-expanded")).toBe("false");
    expect(regions()).toHaveLength(0);
  });

  it("has no axe violations collapsed or with a plate expanded", async () => {
    renderSchedule();
    await voron1();
    expect((await wcag()).violations).toEqual([]);
    fireEvent.click(await voron1());
    expect((await wcag()).violations).toEqual([]);
    fireEvent.click(await trident1());
    expect((await wcag()).violations).toEqual([]);
  });
});
