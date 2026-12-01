import type {
  Health,
  ProfileLayers,
  ProfileSummary,
  SourceFileList,
  StepPartTree,
} from "@print-partner/rust-client";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { OFFLINE_REASON } from "../frame/connection";
import { routes } from "../routes";
import { attachedSourcesInLayerOrder, stepFilesOf } from "./machine";

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

const HEALTH: Health = {
  ok: true,
  authenticated: true,
  authentication_required: true,
  capabilities: [],
  degraded_detail: null,
  discord_oauth_configured: false,
  github_oauth_configured: false,
  multi_user: false,
  owner_mapping_required: false,
  registration_open: false,
  single_user_auth: true,
  single_user_setup_required: false,
  modules: [{ module: "orders", state: "on" }],
};

const BUILD_SUMMARY: ProfileSummary = {
  id: 2,
  name: "Voron Trident",
  order_number: "SO-2004",
  special_request: null,
  part_count: 6,
  accepted_progress: { kind: "ready", total_units: 20, remaining_units: 8 },
  build_stale: false,
  freshness: { status: "current", accepted_input_set_id: 3, accepted_at: "2026-11-20T10:00:00Z" },
  archived_at: null,
  last_used_at: "2026-11-28T15:00:00Z",
  customer: null,
  due_date: null,
};

const TWO_SOURCE_LAYERS: ProfileLayers = {
  profile_id: 2,
  layers: [
    {
      id: 22,
      layer_order: 2,
      layer_type: "addon",
      project_id: 8,
      project_name: "Stealthburner Mod",
    },
    {
      id: 21,
      layer_order: 0,
      layer_type: "base",
      project_id: 5,
      project_name: "Trident Core",
    },
    {
      id: 23,
      layer_order: 1,
      layer_type: "addon",
      project_id: 5,
      project_name: "Trident Core",
    },
  ],
};

const BASE_FILES: SourceFileList = {
  source_id: 5,
  revision_id: 14,
  files: [
    { path: "README.md", kind: "document", size_bytes: 120 },
    { path: "stl/gantry.stl", kind: "stl", size_bytes: 2048 },
    { path: "cad/trident.step", kind: "model", size_bytes: 8192 },
  ],
};

const ADDON_FILES: SourceFileList = {
  source_id: 8,
  revision_id: 19,
  files: [{ path: "cad/toolhead.stp", kind: "model", size_bytes: 3072 }],
};

const part = (
  name: string,
  depth: number,
  productId = `${name}-id`,
  instance: string | null = null,
) => ({
  name,
  product_id: productId,
  instance,
  depth,
});

const stepTree = (
  sourceId: number,
  path: string,
  extra: Partial<StepPartTree>,
): StepPartTree => ({
  source_id: sourceId,
  path,
  state: "queued",
  sha256: null,
  failure: null,
  parts: [],
  ...extra,
});

type Handler = (path: string, url: URL) => Response | Promise<Response>;

function renderMachine(handler: Handler, initialPath = "/builds/2/machine") {
  const fetchMock = vi.fn((rawPath: string) => {
    const url = new URL(rawPath, "http://127.0.0.1");
    if (url.pathname === "/health") return Promise.resolve(json(HEALTH));
    return Promise.resolve(handler(url.pathname, url));
  });
  vi.stubGlobal("fetch", fetchMock);
  const router = createMemoryRouter(routes, { initialEntries: [initialPath] });
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({
    queries: { ...queryClient.getDefaultOptions().queries, retryDelay: 0 },
  });
  render(<App router={router} queryClient={queryClient} />);
  return { router, queryClient, fetchMock };
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("GRE-1967 Machine helpers", () => {
  it("orders attached Sources by layer_order and merges duplicate Source roles", () => {
    expect(
      attachedSourcesInLayerOrder([
        { id: 3, layer_order: 2, layer_type: "addon", project_id: 8, project_name: "Toolhead" },
        { id: 1, layer_order: 0, layer_type: "addon", project_id: 5, project_name: "Frame" },
        { id: 2, layer_order: 0, layer_type: "base", project_id: 5, project_name: "Frame" },
        { id: 4, layer_order: 1, layer_type: "addon", project_id: null, project_name: null },
      ]),
    ).toEqual([
      { id: 5, name: "Frame", roles: ["addon", "base"] },
      { id: 8, name: "Toolhead", roles: ["addon"] },
    ]);
  });

  it("keeps only .step and .stp files", () => {
    expect(
      stepFilesOf([
        { path: "a.stl", kind: "stl", size_bytes: 10 },
        { path: "cad/main.STEP", kind: "model", size_bytes: 20 },
        { path: "cad/tool.stp", kind: "model", size_bytes: 30 },
        { path: "cad/notes.step.txt", kind: "document", size_bytes: 40 },
      ]).map((file) => file.path),
    ).toEqual(["cad/main.STEP", "cad/tool.stp"]);
  });
});

describe("GRE-1967 Machine tab", () => {
  it("renders authoritative Build facts, links to Checkoff and Plan, and discovers multi-Source STEP trees", async () => {
    let tridentAttempt = 0;
    const tridentAnswers: StepPartTree[] = [
      stepTree(5, "cad/trident.step", { state: "queued" }),
      stepTree(5, "cad/trident.step", { state: "converting" }),
      stepTree(5, "cad/trident.step", {
        state: "done",
        sha256: "ab".repeat(32),
        parts: [
          part("Printer", 0, "PRN-1"),
          part("Frame", 1, "FRM-1", "Frame:1"),
          part("Carriage", 2, "CAR-1", "Carriage:1"),
          part("Hotend", 3, "HOT-1", "Hotend:1"),
          part("", 2, "SCR-M3", "Screw:1"),
          part("Bed", 1, "BED-1", "Bed:1"),
        ],
      }),
    ];
    const { fetchMock } = renderMachine((pathname, url) => {
      if (pathname === "/api/v2/plans/2") return json(BUILD_SUMMARY);
      if (pathname === "/api/v2/plans/2/layers") return json(TWO_SOURCE_LAYERS);
      if (pathname === "/api/v1/sources/5/files") return json(BASE_FILES);
      if (pathname === "/api/v1/sources/8/files") return json(ADDON_FILES);
      if (pathname === "/api/v1/sources/5/step-conversion") {
        expect(url.searchParams.get("path")).toBe("cad/trident.step");
        const answer = tridentAnswers[Math.min(tridentAttempt, tridentAnswers.length - 1)]!;
        tridentAttempt += 1;
        return json(answer);
      }
      if (pathname === "/api/v1/sources/8/step-conversion") {
        expect(url.searchParams.get("path")).toBe("cad/toolhead.stp");
        return json(
          stepTree(8, "cad/toolhead.stp", {
            state: "done",
            sha256: "cd".repeat(32),
            parts: [part("Toolhead Body", 0, "TH-1"), part("Fan Duct", 1, "TH-2", "Duct:1")],
          }),
        );
      }
      return json({}, 404);
    });

    await screen.findByRole("heading", { level: 1, name: "Machine" });
    await screen.findByText("Build", { selector: "dt" });
    const tabs = within(screen.getByRole("navigation", { name: "Build sections" })).getAllByRole(
      "link",
    );
    expect(tabs.find((tab) => tab.getAttribute("aria-current") === "page")?.textContent).toBe(
      "Machine",
    );

    const fact = (term: string) =>
      screen.getByText(term, { selector: "dt" }).nextElementSibling;
    expect(fact("Build")?.textContent).toBe("Voron Trident");
    expect(fact("Progress")?.textContent).toContain("12 of 20 units printed");
    expect(screen.getByRole("link", { name: "Open Checkoff" }).getAttribute("href")).toBe(
      "/builds/2/checkoff",
    );
    expect(fact("Plan")?.textContent).toContain("6 parts");
    expect(screen.getByRole("link", { name: "Open Plan" }).getAttribute("href")).toBe(
      "/builds/2/plan",
    );

    expect(await screen.findByText("6 parts", {}, { timeout: 3000 })).toBeTruthy();
    const sourceHeadings = screen
      .getAllByRole("heading", { level: 3 })
      .map((heading) => heading.textContent);
    expect(sourceHeadings[0]).toContain("Trident Core");
    expect(sourceHeadings[0]).toContain("base, addon");
    expect(sourceHeadings[1]).toContain("Stealthburner Mod");
    expect(sourceHeadings[1]).toContain("addon");

    expect(screen.getByText("abababababab")).toBeTruthy();
    const tridentTree = screen.getByRole("list", { name: "Parts of cad/trident.step" });
    expect(within(tridentTree).getByText("Hotend")).toBeTruthy();

    // The second STEP file stays collapsed until expanded, avoiding eager requests.
    expect(
      fetchMock.mock.calls.some(([path]) => String(path).includes("/sources/8/step-conversion")),
    ).toBe(false);

    const filterInput = screen.getByLabelText("Filter parts in trident.step");
    fireEvent.change(filterInput, { target: { value: "hotend" } });
    expect(screen.getByText("1 of 6 parts match.")).toBeTruthy();
    const filteredTridentTree = screen.getByRole("list", { name: "Parts of cad/trident.step" });
    expect(within(filteredTridentTree).getByText("Printer")).toBeTruthy();
    expect(within(filteredTridentTree).getByText("Hotend")).toBeTruthy();
    expect(within(filteredTridentTree).queryByText("Bed")).toBeNull();

    fireEvent.change(filterInput, { target: { value: "does-not-exist" } });
    expect(screen.getByText("No parts match “does-not-exist”.")).toBeTruthy();

    // Collapsing closes the first assembly cleanly, and opening the second loads its tree.
    fireEvent.click(screen.getByRole("button", { name: "Hide part tree of cad/trident.step" }));
    expect(screen.queryByRole("list", { name: "Parts of cad/trident.step" })).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Part tree of cad/toolhead.stp" }));
    const toolheadTree = await screen.findByRole("list", { name: "Parts of cad/toolhead.stp" });
    expect(within(toolheadTree).getByText("Toolhead Body")).toBeTruthy();
    expect(screen.getByText("cdcdcdcdcdcd")).toBeTruthy();
  });

  it("guides the user to Sources when the Build has no layers", async () => {
    renderMachine((pathname) => {
      if (pathname === "/api/v2/plans/2") return json(BUILD_SUMMARY);
      if (pathname === "/api/v2/plans/2/layers") return json({ profile_id: 2, layers: [] });
      return json({}, 404);
    });

    await screen.findByText(/This Build has no attached Sources yet\./);
    expect(screen.getByRole("link", { name: "Choose its base Source" }).getAttribute("href")).toBe(
      "/builds/2/sources",
    );
  });

  it("guides the user to Sources and Library when attached Sources have no STEP files", async () => {
    renderMachine((pathname) => {
      if (pathname === "/api/v2/plans/2") return json(BUILD_SUMMARY);
      if (pathname === "/api/v2/plans/2/layers") {
        return json({
          profile_id: 2,
          layers: [
            {
              id: 21,
              layer_order: 0,
              layer_type: "base",
              project_id: 5,
              project_name: "STL only kit",
            },
          ],
        });
      }
      if (pathname === "/api/v1/sources/5/files") {
        return json({
          source_id: 5,
          revision_id: 14,
          files: [{ path: "stl/part.stl", kind: "stl", size_bytes: 512 }],
        });
      }
      return json({}, 404);
    });

    await screen.findByText(
      "None of this Build's attached Sources contain a STEP (.step or .stp) assembly file.",
    );
    expect(screen.getByRole("link", { name: "Review Build Sources" }).getAttribute("href")).toBe(
      "/builds/2/sources",
    );
    expect(screen.getByRole("link", { name: "Open Library" }).getAttribute("href")).toBe("/library");
  });

  it("shows a per-Source Retry alert without hiding STEP files from another Source", async () => {
    let failBase = true;
    renderMachine((pathname) => {
      if (pathname === "/api/v2/plans/2") return json(BUILD_SUMMARY);
      if (pathname === "/api/v2/plans/2/layers") return json(TWO_SOURCE_LAYERS);
      if (pathname === "/api/v1/sources/5/files") {
        return failBase ? json({ detail: "storage busy" }, 503) : json(BASE_FILES);
      }
      if (pathname === "/api/v1/sources/8/files") return json(ADDON_FILES);
      if (pathname === "/api/v1/sources/8/step-conversion") {
        return json(
          stepTree(8, "cad/toolhead.stp", {
            state: "done",
            sha256: "ef".repeat(32),
            parts: [part("Nozzle Shroud", 0)],
          }),
        );
      }
      if (pathname === "/api/v1/sources/5/step-conversion") {
        return json(
          stepTree(5, "cad/trident.step", {
            state: "done",
            sha256: "12".repeat(32),
            parts: [part("Base Frame", 0)],
          }),
        );
      }
      return json({}, 404);
    });

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Could not load files for Trident Core.");
    expect(await screen.findByText("Nozzle Shroud")).toBeTruthy();

    failBase = false;
    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    const baseToggle = await screen.findByRole("button", {
      name: "Part tree of cad/trident.step",
    });
    expect(baseToggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.getByText("Nozzle Shroud")).toBeTruthy();
    expect(screen.queryByText("Could not load files for Trident Core.")).toBeNull();

    fireEvent.click(baseToggle);
    expect(await screen.findByText("Base Frame")).toBeTruthy();
  });

  it("keeps a user-opened STEP tree and typed filter when an earlier Source finishes later", async () => {
    let resolveBase!: (value: Response) => void;
    const basePending = new Promise<Response>((resolve) => {
      resolveBase = resolve;
    });

    renderMachine((pathname) => {
      if (pathname === "/api/v2/plans/2") return json(BUILD_SUMMARY);
      if (pathname === "/api/v2/plans/2/layers") return json(TWO_SOURCE_LAYERS);
      if (pathname === "/api/v1/sources/5/files") return basePending;
      if (pathname === "/api/v1/sources/8/files") return json(ADDON_FILES);
      if (pathname === "/api/v1/sources/8/step-conversion") {
        return json(
          stepTree(8, "cad/toolhead.stp", {
            state: "done",
            sha256: "cd".repeat(32),
            parts: [part("Toolhead Body", 0, "TH-1"), part("Fan Duct", 1, "TH-2", "Duct:1")],
          }),
        );
      }
      if (pathname === "/api/v1/sources/5/step-conversion") {
        return json(
          stepTree(5, "cad/trident.step", {
            state: "done",
            sha256: "ab".repeat(32),
            parts: [part("Base Frame", 0)],
          }),
        );
      }
      return json({}, 404);
    });

    const addonToggle = await screen.findByRole("button", {
      name: "Part tree of cad/toolhead.stp",
    });
    expect(addonToggle.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(addonToggle);

    const filterInput = await screen.findByLabelText("Filter parts in toolhead.stp");
    fireEvent.change(filterInput, { target: { value: "Fan Duct" } });
    expect(screen.getByText("1 of 2 parts match.")).toBeTruthy();

    resolveBase(json(BASE_FILES));

    const baseToggle = await screen.findByRole("button", {
      name: "Part tree of cad/trident.step",
    });
    expect(baseToggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.getByDisplayValue("Fan Duct")).toBeTruthy();
    expect(screen.getByText("1 of 2 parts match.")).toBeTruthy();
    expect(screen.getByText("Fan Duct")).toBeTruthy();
  });

  it("waits until all Sources finish before auto-opening the first layer-order STEP assembly", async () => {
    let resolveBase!: (value: Response) => void;
    const basePending = new Promise<Response>((resolve) => {
      resolveBase = resolve;
    });

    const { fetchMock } = renderMachine((pathname) => {
      if (pathname === "/api/v2/plans/2") return json(BUILD_SUMMARY);
      if (pathname === "/api/v2/plans/2/layers") return json(TWO_SOURCE_LAYERS);
      if (pathname === "/api/v1/sources/5/files") return basePending;
      if (pathname === "/api/v1/sources/8/files") return json(ADDON_FILES);
      if (pathname === "/api/v1/sources/5/step-conversion") {
        return json(
          stepTree(5, "cad/trident.step", {
            state: "done",
            sha256: "ab".repeat(32),
            parts: [part("Base Frame", 0)],
          }),
        );
      }
      if (pathname === "/api/v1/sources/8/step-conversion") {
        return json(
          stepTree(8, "cad/toolhead.stp", {
            state: "done",
            sha256: "cd".repeat(32),
            parts: [part("Toolhead Body", 0)],
          }),
        );
      }
      return json({}, 404);
    });

    const addonToggle = await screen.findByRole("button", {
      name: "Part tree of cad/toolhead.stp",
    });
    expect(addonToggle.getAttribute("aria-expanded")).toBe("false");
    expect(
      fetchMock.mock.calls.some(([path]) => String(path).includes("/step-conversion")),
    ).toBe(false);

    resolveBase(json(BASE_FILES));
    expect(await screen.findByText("Base Frame")).toBeTruthy();
    expect(addonToggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByText("Toolhead Body")).toBeNull();
  });

  it("explains failed STEP conversions and renders Not found for missing Builds", async () => {
    renderMachine((pathname) => {
      if (pathname === "/api/v2/plans/2") return json(BUILD_SUMMARY);
      if (pathname === "/api/v2/plans/2/layers") {
        return json({
          profile_id: 2,
          layers: [
            { id: 1, layer_order: 0, layer_type: "base", project_id: 5, project_name: "Corrupt" },
          ],
        });
      }
      if (pathname === "/api/v1/sources/5/files") return json(BASE_FILES);
      if (pathname === "/api/v1/sources/5/step-conversion") {
        return json(stepTree(5, "cad/trident.step", { state: "failed", failure: "malformed" }));
      }
      return json({}, 404);
    });

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Conversion failed.");
    expect(alert.textContent).toContain("This STEP file is incomplete, malformed, or unsupported.");

    cleanup();
    renderMachine(() => json({}, 404), "/builds/999/machine");
    expect(await screen.findByRole("heading", { level: 1, name: "Not found" })).toBeTruthy();
  });

  it("keeps loaded Machine data visible when the core goes offline", async () => {
    let online = true;
    const fetchMock = vi.fn((rawPath: string) => {
      const url = new URL(rawPath, "http://127.0.0.1");
      if (url.pathname === "/health") {
        return online ? Promise.resolve(json(HEALTH)) : Promise.reject(new Error("down"));
      }
      if (url.pathname === "/api/v2/plans/2") return Promise.resolve(json(BUILD_SUMMARY));
      if (url.pathname === "/api/v2/plans/2/layers") return Promise.resolve(json(TWO_SOURCE_LAYERS));
      if (url.pathname === "/api/v1/sources/5/files") return Promise.resolve(json(BASE_FILES));
      if (url.pathname === "/api/v1/sources/8/files") return Promise.resolve(json(ADDON_FILES));
      if (url.pathname === "/api/v1/sources/5/step-conversion") {
        return Promise.resolve(
          json(
            stepTree(5, "cad/trident.step", {
              state: "done",
              sha256: "aa".repeat(32),
              parts: [part("Printer", 0)],
            }),
          ),
        );
      }
      return Promise.resolve(json({}, 404));
    });
    vi.stubGlobal("fetch", fetchMock);
    const router = createMemoryRouter(routes, { initialEntries: ["/builds/2/machine"] });
    const queryClient = createQueryClient();
    queryClient.setDefaultOptions({
      queries: { ...queryClient.getDefaultOptions().queries, retryDelay: 0 },
    });
    render(<App router={router} queryClient={queryClient} />);

    await screen.findByText("Printer");
    online = false;
    await act(async () => {
      await queryClient.invalidateQueries({ queryKey: ["core", "health"] });
    });
    expect(await screen.findByText(OFFLINE_REASON, { exact: false })).toBeTruthy();
    expect(screen.getByText("Printer")).toBeTruthy();
  });
});
