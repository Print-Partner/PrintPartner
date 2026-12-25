import type {
  FarmPrinterList,
  FirstRunStatus,
  Health,
  PrinterProbeResult,
  ProfileSummary,
  SourceList,
} from "@print-partner/rust-client";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import axe from "axe-core";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { FIRST_BUILD_STEPS } from "../frame/workflowHelp";
import { routes } from "../routes";
import { deriveFirstRunState, FIRST_RUN_STEPS, formatImportBytes, parseFirstRunStep } from "./firstRun";

type Source = SourceList["sources"][number];
type Printer = FarmPrinterList["printers"][number];

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
const problem = (status: number, detail: string, code?: string) =>
  new Response(
    JSON.stringify({
      type: "urn:print-partner:problem:internal",
      title: status >= 500 ? "Internal Server Error" : "Refused",
      status,
      detail,
      ...(code ? { code } : {}),
    }),
    { status, headers: { "content-type": "application/problem+json" } },
  );

const HEALTH: Health = {
  ok: true, authenticated: true, authentication_required: true, capabilities: [], degraded_detail: null,
  discord_oauth_configured: false, github_oauth_configured: false, multi_user: false, owner_mapping_required: false,
  registration_open: false, single_user_auth: true, single_user_setup_required: false,
  modules: [{ module: "farm", state: "on" }],
};
const FRESH_STATUS: FirstRunStatus = { data_state: "fresh", import_summary: null, sharing_off: true, explicit_listener: false };
const IMPORTED_STATUS: FirstRunStatus = {
  data_state: "imported",
  import_summary: {
    complete: true, source_schema: 34, schema: 51, builds: 3, sources: 2, printers: 2, unmatched_prints: 2,
    rebased_sources: 2, sources_outside: 0, sources_missing: 0, verified_tables: 18, verified_rows: 42, files: 12, bytes: 4096,
  },
  sharing_off: true,
  explicit_listener: true,
};

const source = (id: number, name: string): Source => ({
  id, name, url: "", source_kind: "archive", source_type: "local", role: "unassigned", category: null,
  branch: "main", tag: null, local_path: null, content_available: true, last_synced_at: null, last_commit_sha: null,
  current_source_revision_id: 1, docs_url: null, manifest_community_slug: null, metadata: null, naming_use_defaults: true,
  update_status: null, update_checked_at: null, doc_count: 0,
});
const build = (id: number, name: string): ProfileSummary => ({
  id, name, order_number: null, special_request: null, part_count: 4,
  accepted_progress: { kind: "ready", total_units: 4, remaining_units: 4 },
  build_stale: false,
  freshness: { status: "current", accepted_at: "2026-11-05T18:00:00.000Z", accepted_input_set_id: 1 },
  archived_at: null, last_used_at: null, customer: null, due_date: null,
});
const printer = (id: string, name: string): Printer => ({
  id, name, model: "Voron 2.4", integration: { id: `int-${id}`, kind: "moonraker", connection: "c0de" },
  state: { execution: "idle", bed_clear: "clear", display: "ready" },
  reason: null, last_heard_at: null, progress_percent: null, loaded_filaments: [],
});

interface CoreOptions {
  firstRun?: () => Response | Promise<Response>;
  sources?: () => Response | Promise<Response>;
  builds?: () => Response | Promise<Response>;
  printers?: () => Response | Promise<Response>;
  probe?: (body: unknown) => Response | Promise<Response>;
}

function scriptedCore(options: CoreOptions = {}) {
  const requests: { method: string; path: string; body?: unknown }[] = [];
  const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
    const method = init?.method ?? "GET";
    const body: unknown = init?.body ? JSON.parse(String(init.body)) : undefined;
    requests.push({ method, path, body });
    if (path === "/health") return json(HEALTH);
    if (path === "/api/v2/first-run") return options.firstRun ? options.firstRun() : json(FRESH_STATUS);
    if (path === "/api/v1/sources") return options.sources ? options.sources() : json({ sources: [] });
    if (path === "/api/v2/plans") return options.builds ? options.builds() : json({ profiles: [] });
    if (path === "/api/v2/printers") return options.printers ? options.printers() : json({ printers: [] });
    if (path === "/api/v2/printers/probe" && method === "POST") {
      return options.probe ? options.probe(body) : json({
        reachable: true, kind: "moonraker", capabilities: ["status", "files"],
        credentials_needed: false, reason: "Printer responded successfully.",
      } satisfies PrinterProbeResult);
    }
    if (path === "/api/v2/printer-checkoff") return json({ results: [] });
    if (path === "/api/v2/tasks") return json({ tasks: [], unavailable: [] });
    return problem(404, `Unexpected request: ${method} ${path}`);
  });
  return { fetchMock, requests };
}

function renderApp(entry: string, options: CoreOptions = {}) {
  const core = scriptedCore(options);
  vi.stubGlobal("fetch", core.fetchMock);
  const router = createMemoryRouter(routes, { initialEntries: [entry] });
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({ queries: { ...queryClient.getDefaultOptions().queries, retry: false } });
  const view = render(<App router={router} queryClient={queryClient} />);
  return { ...core, ...view, router };
}

async function expectNoAxeViolations(container: HTMLElement) {
  const result = await axe.run(container, {
    runOnly: { type: "tag", values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"] },
  });
  expect(result.violations).toEqual([]);
}

afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("firstRun pure helpers", () => {
  it("parses allowlisted ?step= values and falls back to data", () => {
    expect(FIRST_RUN_STEPS.map((s) => s.id)).toEqual(["data", "sharing", "printer", "plate"]);
    for (const step of ["data", "sharing", "printer", "plate"] as const) expect(parseFirstRunStep(step)).toBe(step);
    for (const bad of [null, "", "unknown", "__proto__", "PLATE"]) expect(parseFirstRunStep(bad)).toBe("data");
  });

  it("derives step states strictly from live backend and library contents", () => {
    const fresh = deriveFirstRunState({ status: FRESH_STATUS, sources: [], builds: [], printers: [] });
    expect(fresh.data.statusLabel).toBe("Fresh folder");
    expect(fresh.sharing.statusLabel).toBe("Off (loopback)");
    expect(fresh.printer.statusLabel).toBe("Optional");
    expect(fresh.plate.complete).toBe(false);
    expect(fresh.plate.statusLabel).toBe("Needs a Source");

    const sourceOnly = deriveFirstRunState({ status: FRESH_STATUS, sources: [source(1, "Kit A")], builds: [], printers: [] });
    expect(sourceOnly.plate.complete).toBe(false);
    expect(sourceOnly.plate.statusLabel).toBe("Needs a Build");

    const buildOnly = deriveFirstRunState({ status: FRESH_STATUS, sources: [], builds: [build(1, "Loose")], printers: [] });
    expect(buildOnly.plate.complete).toBe(false);
    expect(buildOnly.plate.statusLabel).toBe("Needs a Source");

    const imported = deriveFirstRunState({
      status: IMPORTED_STATUS,
      sources: [source(1, "Kit A")],
      builds: [build(42, "Main Build")],
      printers: [printer("voron", "Voron"), printer("trident", "Trident")],
    });
    expect(imported.data.statusLabel).toBe("Verified Node import");
    expect(imported.sharing.statusLabel).toBe("Off (explicit listener)");
    expect(imported.printer.statusLabel).toBe("2 configured");
    expect(imported.plate.complete).toBe(true);
    expect(imported.plate.firstBuildId).toBe(42);
    expect(imported.plate.statusLabel).toBe("Ready");

    const sharingEnabled = deriveFirstRunState({
      status: { ...FRESH_STATUS, sharing_off: false }, sources: [], builds: [], printers: [],
    });
    expect(sharingEnabled.sharing.statusLabel).toBe("Sharing enabled");
  });

  it("formats imported byte counts cleanly", () => {
    expect(formatImportBytes(0)).toBe("0 B");
    expect(formatImportBytes(512)).toBe("512 B");
    expect(formatImportBytes(1536)).toBe("1.5 KiB");
    expect(formatImportBytes(4096)).toBe("4 KiB");
    expect(formatImportBytes(5 * 1024 * 1024)).toBe("5 MiB");
    expect(formatImportBytes(2.5 * 1024 ** 3)).toBe("2.5 GiB");
    expect(formatImportBytes(-1)).toBe("0 B");
  });
});

describe("FirstRunScreen", () => {
  it("walks through all 4 steps on a fresh folder with zero mutations and supports Skip to Today", async () => {
    const { requests, router } = renderApp("/first-run");
    await screen.findByRole("heading", { level: 1, name: "First-run setup" });
    const nav = await screen.findByRole("navigation", { name: "First-run steps" });
    expect(within(nav).getByRole("button", { name: /Your data/ }).getAttribute("aria-current")).toBe("step");
    expect(screen.getByText(/pp-server import --from <source> --data <new empty folder>/)).toBeTruthy();
    expect((screen.getByRole("button", { name: "Back" }) as HTMLButtonElement).disabled).toBe(true);

    fireEvent.click(screen.getByRole("button", { name: "Next: Sharing is off" }));
    expect(router.state.location.search).toBe("?step=sharing");
    expect(await screen.findByRole("heading", { level: 2, name: "Sharing is off" })).toBeTruthy();
    expect(screen.getByText(/loopback \(127\.0\.0\.1\)/)).toBeTruthy();
    expect(screen.getByRole("link", { name: /Sharing and devices in Settings/ }).getAttribute("href")).toBe("/settings#sharing");

    fireEvent.click(screen.getByRole("button", { name: "Next: Printer probe" }));
    expect(router.state.location.search).toBe("?step=printer");
    expect(await screen.findByRole("heading", { level: 2, name: "Printer probe" })).toBeTruthy();
    expect(screen.getByText(/0 printers configured yet/)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Next: First plate" }));
    expect(router.state.location.search).toBe("?step=plate");
    expect(await screen.findByRole("heading", { level: 2, name: "First plate" })).toBeTruthy();
    const stepsList = screen.getByRole("list", { name: "Your first Build" });
    expect(within(stepsList).getAllByRole("listitem").map((li) => li.textContent)).toEqual([...FIRST_BUILD_STEPS]);
    expect(screen.getByRole("link", { name: "Add a Source in Library" }).getAttribute("href")).toBe("/library");
    expect(screen.getByRole("link", { name: "Create a Build in Builds" }).getAttribute("href")).toBe("/builds");

    fireEvent.click(screen.getByRole("button", { name: "Back" }));
    expect(router.state.location.search).toBe("?step=printer");

    const skip = screen.getByRole("link", { name: "Skip to Today" });
    expect(skip.getAttribute("href")).toBe("/today");
    fireEvent.click(skip);
    await screen.findByRole("heading", { level: 1, name: "Today" });
    expect(router.state.location.pathname).toBe("/today");
    expect(requests.filter((r) => r.method !== "GET")).toEqual([]);
    expect(localStorage.length).toBe(0);
  });

  it("displays verified Node import summary, explicit listener wording, and derived library readiness", async () => {
    const { container, router } = renderApp("/first-run", {
      firstRun: () => json(IMPORTED_STATUS),
      sources: () => json({ sources: [source(1, "Kit One"), source(2, "Kit Two")] }),
      builds: () => json({ profiles: [build(77, "Voron Frame"), build(78, "Gantry")] }),
      printers: () => json({ printers: [printer("voron", "Voron"), printer("trident", "Trident")] }),
    });

    await screen.findByText(/Your original Node data folder was only read and was never modified/);
    expect(document.querySelector('dl[aria-label="Import summary"]')).toBeTruthy();
    expect(screen.getByText("34 -> 51")).toBeTruthy();
    expect(screen.getByText("18 tables, 42 rows")).toBeTruthy();
    expect(screen.getByText("12 files (4 KiB)")).toBeTruthy();
    expect(screen.getByText("2 rebased, 0 outside installation, 0 missing")).toBeTruthy();
    await expectNoAxeViolations(container);

    const stepNav = screen.getByRole("navigation", { name: "First-run steps" });
    fireEvent.click(within(stepNav).getByRole("button", { name: /Sharing is off/ }));
    expect(screen.getByText(/explicit PP_LISTEN_ADDR listener is active/i)).toBeTruthy();
    expect(screen.getByText(/must sign in with an account or API key/i)).toBeTruthy();

    fireEvent.click(within(stepNav).getByRole("button", { name: /Printer probe/ }));
    expect(screen.getByText("2 printers configured.")).toBeTruthy();

    fireEvent.click(within(stepNav).getByRole("button", { name: /First plate/ }));
    expect(screen.getByText("Your library is ready.")).toBeTruthy();
    expect(screen.getByText("2 Sources")).toBeTruthy();
    expect(screen.getByText("2 Builds")).toBeTruthy();
    expect(screen.getByRole("link", { name: "Open Voron Frame" }).getAttribute("href")).toBe("/builds/77");
    const openToday = screen.getByRole("link", { name: "Open Today" });
    expect(openToday.getAttribute("href")).toBe("/today");
    await expectNoAxeViolations(container);

    fireEvent.click(openToday);
    await screen.findByRole("heading", { level: 1, name: "Today" });
    expect(router.state.location.pathname).toBe("/today");
  });

  it("runs a read-only printer probe once without saving integrations or printers", async () => {
    const { requests } = renderApp("/first-run?step=printer", {
      probe: () => json({
        reachable: true, kind: "prusalink", capabilities: ["status", "files"],
        credentials_needed: true, reason: "The printer requires credentials.",
      } satisfies PrinterProbeResult),
    });

    await screen.findByRole("heading", { level: 2, name: "Printer probe" });
    expect(screen.getByText(/never saves credentials and never starts a print/i)).toBeTruthy();
    expect(screen.getByRole("link", { name: "Add a printer in Settings" }).getAttribute("href")).toBe("/settings#printers");

    fireEvent.change(screen.getByLabelText("Kind"), { target: { value: "prusalink" } });
    fireEvent.change(screen.getByLabelText("Address"), { target: { value: "  http://prusa.local  " } });
    fireEvent.click(screen.getByRole("button", { name: "Check address" }));

    const status = await screen.findByRole("status", { name: "Printer probe outcome" });
    await waitFor(() => expect(status.textContent).toContain("The printer requires credentials."));
    expect(status.textContent).toContain("Yes");
    expect(status.textContent).toContain("PrusaLink");
    expect(status.textContent).toContain("status, files");
    expect(requests.filter((r) => r.method !== "GET")).toEqual([
      { method: "POST", path: "/api/v2/printers/probe", body: { kind: "prusalink", address: "http://prusa.local" } },
    ]);
  });

  it("shows an alert when the printer probe fails", async () => {
    renderApp("/first-run?step=printer", {
      probe: () => problem(429, "Too many printer probes; try again shortly", "throttled"),
    });
    await screen.findByRole("heading", { level: 2, name: "Printer probe" });
    fireEvent.change(screen.getByLabelText("Address"), { target: { value: "http://voron.local" } });
    fireEvent.click(screen.getByRole("button", { name: "Check address" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Too many printer probes; try again shortly");
  });

  it("offers no printer check on a page that stays open after sign-out", async () => {
    let ended = false;
    const { router } = renderApp("/first-run?step=printer", {
      printers: () => (ended ? problem(401, "Authentication required") : problem(500, "Printers down")),
      probe: () => problem(401, "Authentication required"),
    });
    const why = await screen.findByText(/^Could not load configured printers right now\./);
    expect(why.textContent).toContain("You can still check a printer address below");
    ended = true;
    fireEvent.input(screen.getByLabelText("Address"), { target: { value: "http://voron.local" } });
    fireEvent.click(screen.getByRole("button", { name: "Check address" }));
    await screen.findByText(/^You were signed out\. Copy/);
    expect(router.state.location.pathname).toBe("/first-run");
    const check = screen.getByRole("button", { name: "Check address" });
    expect(check.getAttribute("aria-disabled")).toBe("true");
    expect(document.getElementById(check.getAttribute("aria-describedby")!)!.textContent).toBe(
      "You were signed out.",
    );
    expect(why.textContent).toBe(
      "Could not load configured printers right now. After you sign in, check a printer address here or manage printers in Settings.",
    );
  });

  it("shows unreachable probe outcomes with empty capabilities cleanly", async () => {
    renderApp("/first-run?step=printer", {
      probe: () => json({
        reachable: false, kind: null, capabilities: [], credentials_needed: false,
        reason: "Could not reach the printer at an allowed HTTP address.",
      } satisfies PrinterProbeResult),
    });
    await screen.findByRole("heading", { level: 2, name: "Printer probe" });
    fireEvent.change(screen.getByLabelText("Address"), { target: { value: "http://offline.local" } });
    fireEvent.click(screen.getByRole("button", { name: "Check address" }));
    const status = await screen.findByRole("status", { name: "Printer probe outcome" });
    expect(status.textContent).toContain("Could not reach the printer at an allowed HTTP address.");
    expect(status.textContent).toContain("Unidentified");
    expect(status.textContent).toContain("None reported");
  });

  it("renders 500 first_run_unavailable with Retry and zero filesystem path leaks, and degrades secondary failures cleanly", async () => {
    let failFirstRun = true;
    renderApp("/first-run", {
      firstRun: () =>
        failFirstRun ? problem(500, "Could not inspect first-run status", "first_run_unavailable") : json(FRESH_STATUS),
      sources: () => problem(500, "Sources down"),
      builds: () => problem(500, "Builds down"),
      printers: () => problem(500, "Printers down"),
    });

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Could not load First-run setup.");
    expect(alert.textContent).toContain("Could not inspect first-run status");
    expect(document.body.textContent).not.toMatch(/\/var\/|\/data\/|import-report\.json/);

    failFirstRun = false;
    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    await screen.findByRole("heading", { level: 2, name: "Your data" });

    const stepNav = screen.getByRole("navigation", { name: "First-run steps" });
    fireEvent.click(within(stepNav).getByRole("button", { name: /Printer probe/ }));
    expect(await screen.findByText(/Could not load configured printers right now/)).toBeTruthy();

    fireEvent.click(within(stepNav).getByRole("button", { name: /First plate/ }));
    expect(await screen.findByText("Could not load Sources.")).toBeTruthy();
    expect(screen.getByText("Could not load Builds.")).toBeTruthy();
  });

  it("parses ?step= query parameter and falls back to Step 1 on invalid values", async () => {
    const { router } = renderApp("/first-run?step=plate");
    expect(await screen.findByRole("heading", { level: 2, name: "First plate" })).toBeTruthy();
    await act(async () => { await router.navigate("/first-run?step=invalid-step"); });
    expect(await screen.findByRole("heading", { level: 2, name: "Your data" })).toBeTruthy();
  });

  it("passes axe-core WCAG 2.2 AA audit across the fresh wizard", async () => {
    const { container } = renderApp("/first-run");
    await screen.findByRole("heading", { level: 2, name: "Your data" });
    await expectNoAxeViolations(container);

    const stepNav = screen.getByRole("navigation", { name: "First-run steps" });
    fireEvent.click(within(stepNav).getByRole("button", { name: /Printer probe/ }));
    await screen.findByRole("heading", { level: 2, name: "Printer probe" });
    await expectNoAxeViolations(container);

    fireEvent.click(within(stepNav).getByRole("button", { name: /First plate/ }));
    await screen.findByRole("heading", { level: 2, name: "First plate" });
    await expectNoAxeViolations(container);
  });
});

describe("Today FirstRunPrompt and Command Palette", () => {
  it("shows FirstRunPrompt on empty Today for a fresh install and navigates to /first-run", async () => {
    const { router } = renderApp("/today");
    const prompt = await screen.findByRole("region", { name: "First-run setup" });
    expect(prompt.textContent).toContain("Fresh Rust data folder");
    expect(prompt.textContent).toContain("Network sharing is off (loopback only).");

    const link = within(prompt).getByRole("link", { name: "Open first-run setup" });
    expect(link.getAttribute("href")).toBe("/first-run");
    fireEvent.click(link);
    await screen.findByRole("heading", { level: 1, name: "First-run setup" });
    expect(router.state.location.pathname).toBe("/first-run");
  });

  it("shows FirstRunPrompt on empty Today when data_state is imported even if Sources and Builds exist", async () => {
    renderApp("/today", {
      firstRun: () => json(IMPORTED_STATUS),
      sources: () => json({ sources: [source(1, "Kit A")] }),
      builds: () => json({ profiles: [build(10, "Imported Build")] }),
    });
    const prompt = await screen.findByRole("region", { name: "First-run setup" });
    expect(prompt.textContent).toContain("Imported Node installation (3 Builds, 2 Sources, 2 printers).");
    expect(prompt.textContent).toContain("explicit listener requires sign-in");
  });

  it("suppresses FirstRunPrompt on empty Today when GET /api/v2/first-run returns 404 or fresh library is populated", async () => {
    renderApp("/today", { firstRun: () => problem(404, "Not Found") });
    await screen.findByText("No other open tasks.");
    expect(screen.queryByRole("region", { name: "First-run setup" })).toBeNull();

    cleanup();
    renderApp("/today", {
      firstRun: () => json(FRESH_STATUS),
      sources: () => json({ sources: [source(1, "Kit A")] }),
      builds: () => json({ profiles: [build(10, "Build")] }),
    });
    await screen.findByText("No other open tasks.");
    await waitFor(() => expect(screen.queryByRole("region", { name: "First-run setup" })).toBeNull());

    cleanup();
    renderApp("/today", {
      firstRun: () => json(FRESH_STATUS),
      sources: () => problem(500, "Sources unavailable"),
      builds: () => json({ profiles: [] }),
    });
    await screen.findByText("No other open tasks.");
    await waitFor(() => expect(screen.queryByRole("region", { name: "First-run setup" })).toBeNull());
  });

  it("navigates to /first-run from the Command Palette", async () => {
    const { router } = renderApp("/today");
    await screen.findByRole("heading", { level: 1, name: "Today" });
    act(() => { fireEvent.keyDown(document.body, { key: "k", ctrlKey: true }); });
    const input = screen.getByRole("combobox");
    fireEvent.change(input, { target: { value: "first-run" } });
    expect(screen.getByRole("option", { name: "Open first-run setup" })).toBeTruthy();
    fireEvent.keyDown(input, { key: "Enter" });
    await screen.findByRole("heading", { level: 1, name: "First-run setup" });
    expect(router.state.location.pathname).toBe("/first-run");
  });
});
