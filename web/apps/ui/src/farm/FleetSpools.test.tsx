import type { FarmPrinterList, FleetSpoolList, Health } from "@print-partner/rust-client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import axe from "axe-core";
import { createMemoryRouter, MemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { fleetSpool, SPOOL_ID, SPOOLS_OFF, spoolsReady } from "../core/spools.test-utils";
import { ConnectionOverride, OFFLINE_REASON } from "../frame/connection";
import { routes } from "../routes";
import { LoadedSlotsPicker } from "./LoadedSlotsPicker";

type FarmPrinter = FarmPrinterList["printers"][number];
type Slot = FarmPrinter["loaded_filaments"][number];

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

const HEALTH: Health = {
  ok: true,
  authenticated: true,
  authentication_required: true,
  capabilities: [],
  multi_user: false,
  registration_open: false,
  modules: [{ module: "farm", state: "on" }],
};

const micron = (loaded: Slot[] = []): FarmPrinter => ({
  id: "p1",
  name: "Micron",
  model: "Micron",
  integration: { id: "int-p1", kind: "moonraker", connection: "c0de" },
  state: { execution: "idle", bed_clear: "clear", display: "ready" },
  reason: null,
  last_heard_at: null,
  progress_percent: null,
  loaded_filaments: loaded,
});

const CONFIG = {
  id: "p1",
  name: "Micron",
  model: "Micron",
  integration_id: "int-p1",
  bed_width_mm: 180,
  bed_depth_mm: 180,
  bed_height_mm: 180,
  margin_mm: 5,
  max_filament_slots: 2,
};

const MIXED = spoolsReady(
  [
    fleetSpool({ loaded_on: [{ printer_id: "p1", printer_name: "Micron", slot: 1 }] }),
    fleetSpool({
      spool_id: "spoolman:local:spool:12",
      name: null,
      material: "PETG",
      color_hex: null,
      remaining_grams: null,
      initial_grams: null,
      location: null,
      lot_nr: null,
    }),
  ],
  [
    { id: "local", status: "read" },
    { id: "garage", status: "unreachable" },
    { id: "old", status: "disabled" },
  ],
);

type Put = { slots: unknown[] };

function core({
  spools = MIXED as FleetSpoolList | null,
  printers = [micron()],
  put = (): Response => json({ printer_id: "p1", loaded_filaments: [] }),
} = {}) {
  const puts: Put[] = [];
  const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
    if (init?.method === "PUT" && /^\/api\/v2\/printers\/p\d\/loaded-filaments$/.test(path)) {
      puts.push(JSON.parse(String(init.body)) as Put);
      return put();
    }
    if (path === "/health") return json(HEALTH);
    if (path === "/api/v2/printers") return json({ printers });
    if (/^\/api\/v2\/printers\/p\d$/.test(path)) return json(CONFIG);
    if (path === "/api/v2/spools")
      return spools ? json(spools) : json({ title: "Bad Gateway" }, 502);
    if (path === "/api/v2/printer-send-queue") return json({ items: [] });
    if (path === "/api/v2/printer-checkoff") return json({ results: [] });
    return json({ title: "Not Found" }, 404);
  });
  return {
    fetchMock,
    puts,
    reads: (p: string) => fetchMock.mock.calls.filter(([c]) => c === p).length,
  };
}

function renderFarm(fake: ReturnType<typeof core>) {
  vi.stubGlobal("fetch", fake.fetchMock);
  const router = createMemoryRouter(routes, { initialEntries: ["/farm"] });
  return render(<App router={router} queryClient={createQueryClient()} />);
}

function renderPicker(fake: ReturnType<typeof core>, loaded: Slot[], offline = false) {
  vi.stubGlobal("fetch", fake.fetchMock);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const ui = (printerId: string, slots: Slot[]) => (
    <QueryClientProvider client={client}>
      <MemoryRouter>
        <ConnectionOverride status={offline ? "offline" : "online"}>
          <LoadedSlotsPicker printerId={printerId} loaded={slots} />
        </ConnectionOverride>
      </MemoryRouter>
    </QueryClientProvider>
  );
  const view = render(ui("p1", loaded));
  return { show: (printerId: string, slots: Slot[]) => view.rerender(ui(printerId, slots)) };
}

const wcag = (el: Element) =>
  axe.run(el, {
    runOnly: {
      type: "tag",
      values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"],
    },
  });

const panel = () => screen.findByRole("region", { name: "Fleet Spools" });
const slotSelect = (n: number) =>
  screen.findByRole<HTMLSelectElement>("combobox", { name: `Slot ${n}` });
const save = () => fireEvent.click(screen.getByRole("button", { name: "Save slots" }));

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("Fleet Spools panel (GRE-2233)", () => {
  it("says the Spoolman module is off and links to Settings", async () => {
    renderFarm(core({ spools: SPOOLS_OFF }));
    const region = await panel();
    expect(await within(region).findByText("The Spoolman module is off.")).toBeTruthy();
    const link = within(region).getByRole("link", { name: "See Modules in Settings" });
    expect(link.getAttribute("href")).toBe("/settings#modules");
  });

  it("lists each integration's status, every spool's facts, and where it is loaded", async () => {
    const { container } = renderFarm(core());
    const region = await panel();
    const integrations = await within(region).findByRole("list", { name: "Spoolman integrations" });
    expect(
      within(integrations)
        .getAllByRole("listitem")
        .map((li) => li.textContent),
    ).toEqual([
      "local: Read",
      "garage: Unreachable, its spools are not listed",
      "old: Disabled, not contacted",
    ]);
    const known = within(region).getByRole("heading", { name: "S-11" }).closest("li")!;
    expect(known.textContent).toContain("620 g of 1000 g");
    expect(known.textContent).toContain("Shelf A");
    expect(known.textContent).toContain("LOT-7");
    expect(within(known).getByRole("list", { name: "Loaded on" }).textContent).toBe(
      "Micron, slot 1",
    );
    expect(known.querySelector(".pp-filament-swatch")?.getAttribute("style")).toContain(
      "background",
    );
    const unknown = within(region).getByRole("heading", { name: "Spool 12" }).closest("li")!;
    const facts = [...unknown.querySelectorAll("dd")].map((dd) => dd.textContent);
    expect(facts).toEqual([
      "Prusament PETG",
      "Not recorded",
      "Not recorded",
      "Not recorded",
      "Not recorded",
    ]);
    expect(unknown.textContent).toContain("Not loaded on a printer");
    expect(unknown.textContent).not.toMatch(/\b0 g\b/);
    expect((await wcag(container)).violations).toEqual([]);
  });

  it("filters spools by any shown fact", async () => {
    renderFarm(core());
    const region = await panel();
    const search = await within(region).findByRole("searchbox", { name: "Search spools" });
    fireEvent.change(search, { target: { value: "petg" } });
    expect(within(region).queryByRole("heading", { name: "S-11" })).toBeNull();
    expect(within(region).getByRole("heading", { name: "Spool 12" })).toBeTruthy();
    expect(within(region).getByRole("status").textContent).toBe("1 of 2 spools match");
    fireEvent.change(search, { target: { value: "micron" } });
    expect(within(region).getByRole("heading", { name: "S-11" })).toBeTruthy();
  });

  it("shows 0 g as 0 g, and says when no integration could be read", async () => {
    renderFarm(core({ spools: spoolsReady([fleetSpool({ remaining_grams: 0 })]) }));
    const region = await panel();
    const row = (await within(region).findByRole("heading", { name: "S-11" })).closest("li")!;
    expect(row.textContent).toContain("0 g of 1000 g");
    cleanup();
    renderFarm(core({ spools: spoolsReady([], [{ id: "garage", status: "unreachable" }]) }));
    expect(
      await within(await panel()).findByText(
        "No Spoolman integration was read, so no spools are listed.",
      ),
    ).toBeTruthy();
  });

  it("says when Spoolman cannot be read, without blocking the printers", async () => {
    renderFarm(core({ spools: null }));
    expect(await screen.findByRole("table", { name: "Printers" })).toBeTruthy();
    const region = await panel();
    await waitFor(
      () =>
        expect(within(region).getByRole("alert").textContent).toMatch(
          /Could not read Spoolman spools/,
        ),
      { timeout: 5_000 },
    );
  });
});

describe("Loaded-filament slot picker (GRE-2233)", () => {
  it("opens from the Farm printer sheet and assigns a spool to a slot", async () => {
    const fake = core();
    renderFarm(fake);
    fireEvent.click(await screen.findByRole("button", { name: "Micron" }));
    const dialog = await screen.findByRole("dialog", { name: "Micron" });
    const slot1 = await within(dialog).findByRole<HTMLSelectElement>("combobox", {
      name: "Slot 1",
    });
    await waitFor(() => expect(slot1.options.length).toBe(3));
    fireEvent.change(slot1, { target: { value: SPOOL_ID } });
    const printerReads = fake.reads("/api/v2/printers");
    const spoolReads = fake.reads("/api/v2/spools");
    fireEvent.click(within(dialog).getByRole("button", { name: "Save slots" }));
    expect(await within(dialog).findByText("Saved the loaded filament.")).toBeTruthy();
    expect(fake.puts).toEqual([
      {
        slots: [
          {
            slot: 1,
            spool_id: SPOOL_ID,
            filament_color_id: "spoolman:local:filament:2",
            label: "PLA S-11",
          },
        ],
      },
    ]);
    await waitFor(() => expect(fake.reads("/api/v2/printers")).toBeGreaterThan(printerReads));
    await waitFor(() => expect(fake.reads("/api/v2/spools")).toBeGreaterThan(spoolReads));
    expect((await wcag(dialog)).violations).toEqual([]);
  });

  it("clears a slot and keeps a stored filament that names no spool", async () => {
    const fake = core();
    renderPicker(fake, [
      {
        slot: 1,
        filament_color_id: "spoolman:local:filament:2",
        label: "PLA S-11",
        spool_id: SPOOL_ID,
      },
      { slot: 2, filament_color_id: "bambu-pla-black", label: "PLA Black" },
    ]);
    const slot1 = await slotSelect(1);
    expect(slot1.value).toBe(SPOOL_ID);
    expect((await slotSelect(2)).value).toBe("keep");
    fireEvent.change(slot1, { target: { value: "" } });
    save();
    await screen.findByText("Saved the loaded filament.");
    expect(fake.puts).toEqual([
      { slots: [{ slot: 2, filament_color_id: "bambu-pla-black", label: "PLA Black" }] },
    ]);
  });

  it("never carries one printer's unsaved choices or refusal onto another", async () => {
    const fake = core({ put: () => json({ title: "Refused", detail: "No", status: 400 }, 400) });
    const { show } = renderPicker(fake, []);
    const slot1 = await slotSelect(1);
    await waitFor(() => expect(slot1.options.length).toBe(3));
    fireEvent.change(slot1, { target: { value: SPOOL_ID } });
    save();
    await screen.findByRole("alert");
    show("p2", []);
    await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
    expect((await slotSelect(1)).value).toBe("");
  });

  it("rereads the printer after a save and then shows the slots as reread", async () => {
    const fake = core();
    const { show } = renderPicker(fake, []);
    const slot1 = await slotSelect(1);
    await waitFor(() => expect(slot1.options.length).toBe(3));
    const configReads = fake.reads("/api/v2/printers/p1");
    fireEvent.change(slot1, { target: { value: SPOOL_ID } });
    save();
    await screen.findByText("Saved the loaded filament.");
    await waitFor(() => expect(fake.reads("/api/v2/printers/p1")).toBeGreaterThan(configReads));
    // The local choice is dropped once the reread settles, so the slot follows `loaded`.
    await waitFor(() => expect(slot1.value).toBe(""));
    show("p1", [{ slot: 1, filament_color_id: "f", label: "PLA", spool_id: SPOOL_ID }]);
    expect((await slotSelect(1)).value).toBe(SPOOL_ID);
  });

  it("stays focusable but sends nothing while offline, and says why", async () => {
    const fake = core();
    renderPicker(fake, [], true);
    await slotSelect(1);
    const button = screen.getByRole("button", { name: "Save slots" });
    expect(button.getAttribute("aria-disabled")).toBe("true");
    expect(button.getAttribute("aria-describedby")).toBeTruthy();
    expect(screen.getByText(OFFLINE_REASON)).toBeTruthy();
    button.focus();
    expect(document.activeElement).toBe(button);
    save();
    expect(fake.puts).toEqual([]);
  });

  it("keeps the choices and lists each refused field on a 400", async () => {
    const fake = core({
      put: () =>
        json(
          {
            type: "urn:print-partner:problem:validation",
            title: "Invalid printer",
            status: 400,
            code: "invalid_printer",
            detail: "The slots are not valid",
            errors: [{ pointer: "/slots/0/spool_id", detail: "spool is already named" }],
          },
          400,
        ),
    });
    renderPicker(fake, []);
    const slot1 = await slotSelect(1);
    await waitFor(() => expect(slot1.options.length).toBe(3));
    fireEvent.change(slot1, { target: { value: SPOOL_ID } });
    save();
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Nothing was saved: The slots are not valid");
    expect(alert.textContent).toContain("/slots/0/spool_id: spool is already named");
    expect(slot1.value).toBe(SPOOL_ID);
  });

  it("says the printer is gone on a 404 and offers a retry on a 409", async () => {
    let status = 404;
    const fake = core({
      put: () => json({ title: "Refused", detail: "Changed elsewhere", status }, status),
    });
    renderPicker(fake, []);
    await slotSelect(1);
    save();
    expect((await screen.findByRole("alert")).textContent).toBe(
      "This printer no longer exists, so nothing was saved.",
    );
    status = 409;
    save();
    await waitFor(() =>
      expect(screen.getByRole("alert").textContent).toBe("Nothing was saved: Changed elsewhere"),
    );
  });
});
