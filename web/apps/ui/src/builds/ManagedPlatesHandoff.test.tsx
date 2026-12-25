import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { OFFLINE_REASON } from "../frame/connection";
import { routes } from "../routes";
import { health, json, problem } from "./sendQueueFake.test-utils";

const READY_PLATES = {
  kind: "ready",
  plate_revision_id: 4,
  plate_revision_number: 2,
  plates: [
    {
      plate_id: "plate_1",
      ordinal: 1,
      printer: { id: "p-1", name: "Micron", model: "Voron Micron" },
      units: [{ token: "ppu_1" }, { token: "ppu_2" }],
    },
    {
      plate_id: "plate_2",
      ordinal: 2,
      printer: { id: "p-2", name: "Voron 2.4", model: "Voron 2.4" },
      units: [{ token: "ppu_3" }],
    },
  ],
  unplaced: [],
  unassigned: [],
};

type Answer = Response | Promise<Response>;

function setup({
  plates = () => json(READY_PLATES),
  picker = () =>
    json({
      default_instance_id: "orca",
      instances: [
        { id: "orca", name: "OrcaSlicer", available: true },
        { id: "prusa", name: "PrusaSlicer", available: true },
      ],
    }),
  handoff = (body: unknown) => {
    const instanceId =
      typeof body === "object" &&
      body !== null &&
      "instance_id" in body &&
      typeof body.instance_id === "string"
        ? body.instance_id
        : "orca";
    return json({
      instance_id: instanceId,
      filename: "revision-4-plate-2-abc123.3mf",
      already_delivered: false,
    });
  },
  managedDownload = () => new Response(new Uint8Array([80, 75]), { status: 200 }),
  healthResponse = () => json(health("off")),
}: {
  plates?: () => Answer;
  picker?: () => Answer;
  handoff?: (body: unknown) => Answer;
  managedDownload?: (path: string, init?: RequestInit) => Answer;
  healthResponse?: () => Answer;
} = {}) {
  const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
    if (path === "/health") return healthResponse();
    if (path === "/api/v2/plans/2/plates") return plates();
    if (path === "/api/v2/slicer-instances") return picker();
    if (path === "/api/v2/plans/2/exports/slicer-handoff" && init?.method === "POST") {
      return handoff(JSON.parse(String(init.body)));
    }
    if (path.startsWith("/api/v2/plans/2/exports/managed-3mf")) {
      return managedDownload(path, init);
    }
    return json(
      { type: "urn:print-partner:problem:not-found", title: "Not Found", status: 404 },
      404,
    );
  });
  vi.stubGlobal("fetch", fetchMock);
  const router = createMemoryRouter(routes, { initialEntries: ["/builds/2/production"] });
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({
    queries: { ...queryClient.getDefaultOptions().queries, retryDelay: 0 },
  });
  render(<App router={router} queryClient={queryClient} />);
  return { fetchMock, queryClient, router };
}

function captureDownloads() {
  const clicked: { href: string | null; download: string | null }[] = [];
  vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (
    this: HTMLAnchorElement,
  ) {
    clicked.push({ href: this.getAttribute("href"), download: this.getAttribute("download") });
  });
  return clicked;
}

const section = async () => within(await screen.findByRole("region", { name: "Managed Plates" }));

function postedHandoffBodies(fetchMock: ReturnType<typeof setup>["fetchMock"]): unknown[] {
  return fetchMock.mock.calls
    .filter(
      ([path, init]) =>
        path === "/api/v2/plans/2/exports/slicer-handoff" && init?.method === "POST",
    )
    .map(([, init]) => JSON.parse(String(init?.body)));
}

function describedByText(button: HTMLElement): string | null {
  const id = button.getAttribute("aria-describedby");
  if (!id) return null;
  return document.getElementById(id)?.textContent ?? null;
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("Managed Plates local slicer picker and handoff", () => {
  it("preselects the available default slicer and only hands off a Plate on explicit click", async () => {
    let calls = 0;
    const { fetchMock } = setup({
      handoff: (body) => {
        calls += 1;
        const instanceId =
          typeof body === "object" &&
          body !== null &&
          "instance_id" in body &&
          typeof body.instance_id === "string"
            ? body.instance_id
            : null;
        const ordinal =
          typeof body === "object" &&
          body !== null &&
          "plate_ordinal" in body &&
          typeof body.plate_ordinal === "number"
            ? body.plate_ordinal
            : 0;
        return json({
          instance_id: instanceId,
          filename: `revision-4-plate-${ordinal}-deadbeef.3mf`,
          already_delivered: calls > 1,
        });
      },
    });
    const ui = await section();
    const picker = await ui.findByLabelText<HTMLSelectElement>("Local slicer");
    expect(picker.value).toBe("orca");
    expect(ui.getByText("Configured default: OrcaSlicer.").textContent).toBe(
      "Configured default: OrcaSlicer.",
    );
    expect(postedHandoffBodies(fetchMock)).toEqual([]);

    fireEvent.click(ui.getByRole("button", { name: "Send Plate 2 to slicer" }));
    const status = await ui.findByRole("status");
    expect(status.textContent).toBe(
      "Handed off Plate 2 to OrcaSlicer as revision-4-plate-2-deadbeef.3mf. Open or copy it in your slicer; no print was sent.",
    );
    expect(postedHandoffBodies(fetchMock)).toEqual([
      {
        plate_revision_id: 4,
        plate_ordinal: 2,
        instance_id: "orca",
      },
    ]);

    fireEvent.change(picker, { target: { value: "prusa" } });
    expect(postedHandoffBodies(fetchMock)).toHaveLength(1);

    fireEvent.click(ui.getByRole("button", { name: "Send Plate 2 to slicer" }));
    await waitFor(() =>
      expect(ui.getByRole("status").textContent).toBe(
        "Plate 2 was already handed off to PrusaSlicer as revision-4-plate-2-deadbeef.3mf. Open or copy it in your slicer; no print was sent.",
      ),
    );
    expect(postedHandoffBodies(fetchMock)).toEqual([
      {
        plate_revision_id: 4,
        plate_ordinal: 2,
        instance_id: "orca",
      },
      {
        plate_revision_id: 4,
        plate_ordinal: 2,
        instance_id: "prusa",
      },
    ]);
  });

  it("shows unavailable default honestly without silently switching and keeps managed 3MF download available", async () => {
    const clicked = captureDownloads();
    const { fetchMock } = setup({
      picker: () =>
        json({
          default_instance_id: null,
          instances: [
            { id: "bambu", name: "Bambu Studio", available: false },
            { id: "orca", name: "OrcaSlicer", available: true },
          ],
        }),
    });
    const ui = await section();
    const picker = await ui.findByLabelText<HTMLSelectElement>("Local slicer");
    expect(picker.value).toBe("");
    expect(
      ui.getByText(/No available default slicer is active\. Print Partner did not switch/)
        .textContent,
    ).toBe(
      "No available default slicer is active. Print Partner did not switch slicers automatically; pick an available slicer below, or use Download managed 3MF.",
    );
    const bambuOption = ui.getByRole<HTMLOptionElement>("option", {
      name: "Bambu Studio (unavailable)",
    });
    expect(bambuOption.disabled).toBe(true);

    const sendPlate1 = ui.getByRole("button", { name: "Send Plate 1 to slicer" });
    expect(sendPlate1.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(sendPlate1);
    expect(postedHandoffBodies(fetchMock)).toEqual([]);

    fireEvent.click(ui.getByRole("button", { name: "Download managed 3MF" }));
    await waitFor(() =>
      expect(clicked).toEqual([
        { href: "/api/v2/plans/2/exports/managed-3mf?plate_revision_id=4", download: "" },
      ]),
    );

    fireEvent.change(picker, { target: { value: "orca" } });
    expect(sendPlate1.getAttribute("aria-disabled")).toBeNull();
    fireEvent.click(sendPlate1);
    await waitFor(() =>
      expect(postedHandoffBodies(fetchMock)).toEqual([
        {
          plate_revision_id: 4,
          plate_ordinal: 1,
          instance_id: "orca",
        },
      ]),
    );
  });

  it("shows missing default honestly without auto-selecting an available slicer", async () => {
    const { fetchMock } = setup({
      picker: () =>
        json({
          default_instance_id: null,
          instances: [{ id: "orca", name: "OrcaSlicer", available: true }],
        }),
    });
    const ui = await section();
    const picker = await ui.findByLabelText<HTMLSelectElement>("Local slicer");
    expect(picker.value).toBe("");
    expect(ui.getByText(/No default slicer is configured/).textContent).toBe(
      "No default slicer is configured. Print Partner did not choose one automatically; pick a slicer below, or use Download managed 3MF.",
    );
    expect(
      ui.getByRole("button", { name: "Send Plate 1 to slicer" }).getAttribute("aria-disabled"),
    ).toBe("true");
    expect(postedHandoffBodies(fetchMock)).toEqual([]);
  });

  it("disables slicer selection when all configured inboxes are unavailable while keeping managed 3MF download", async () => {
    const clicked = captureDownloads();
    setup({
      picker: () =>
        json({
          default_instance_id: null,
          instances: [{ id: "orca", name: "OrcaSlicer", available: false }],
        }),
    });
    const ui = await section();
    const picker = await ui.findByLabelText<HTMLSelectElement>("Local slicer");
    expect(picker.disabled).toBe(true);
    expect(ui.getByText(/All configured local slicer inboxes are unavailable/).textContent).toBe(
      "All configured local slicer inboxes are unavailable. Download managed 3MF instead.",
    );
    expect(
      ui.getByRole("button", { name: "Send Plate 1 to slicer" }).getAttribute("aria-disabled"),
    ).toBe("true");

    fireEvent.click(ui.getByRole("button", { name: "Download managed 3MF" }));
    await waitFor(() =>
      expect(clicked).toEqual([
        { href: "/api/v2/plans/2/exports/managed-3mf?plate_revision_id=4", download: "" },
      ]),
    );
  });

  it("handles empty slicer config, desktop-only 404/403, and picker retry without blocking managed 3MF download", async () => {
    const clicked = captureDownloads();
    setup({
      picker: () => json({ default_instance_id: null, instances: [] }),
    });
    const ui = await section();
    expect((await ui.findByText(/No local slicers are configured/)).textContent).toBe(
      "No local slicers are configured. Download managed 3MF still works.",
    );
    expect(ui.queryByRole("button", { name: /Send Plate/ })).toBeNull();
    fireEvent.click(ui.getByRole("button", { name: "Download managed 3MF" }));
    await waitFor(() =>
      expect(clicked).toEqual([
        { href: "/api/v2/plans/2/exports/managed-3mf?plate_revision_id=4", download: "" },
      ]),
    );

    cleanup();
    setup({
      picker: () => problem(403, "forbidden", "Local desktop only"),
    });
    const desktopOnly = await section();
    expect(
      (
        await desktopOnly.findByText(
          /Local slicer handoff is only available in the local desktop app \(Local desktop only\)/,
        )
      ).textContent,
    ).toBe(
      "Local slicer handoff is only available in the local desktop app (Local desktop only). Download managed 3MF still works.",
    );
    expect(
      desktopOnly.getByRole("button", { name: "Download managed 3MF" }).getAttribute("aria-disabled"),
    ).toBeNull();

    cleanup();
    let failPicker = true;
    setup({
      picker: () =>
        failPicker
          ? problem(503, "unavailable", "Slicer inbox read failed")
          : json({
              default_instance_id: "orca",
              instances: [{ id: "orca", name: "OrcaSlicer", available: true }],
            }),
    });
    const errored = await section();
    expect((await errored.findByRole("alert")).textContent).toContain("Slicer inbox read failed");
    expect(
      errored.getByRole("button", { name: "Download managed 3MF" }).getAttribute("aria-disabled"),
    ).toBeNull();
    failPicker = false;
    fireEvent.click(errored.getByRole("button", { name: "Retry" }));
    expect((await errored.findByLabelText<HTMLSelectElement>("Local slicer")).value).toBe("orca");
  });

  it("clears selection without silently switching when the chosen slicer becomes unavailable on refresh", async () => {
    let refresh = false;
    const { queryClient } = setup({
      picker: () =>
        json(
          refresh
            ? {
                default_instance_id: "orca",
                instances: [
                  { id: "bambu", name: "Bambu Studio", available: false },
                  { id: "orca", name: "OrcaSlicer", available: true },
                ],
              }
            : {
                default_instance_id: "orca",
                instances: [
                  { id: "bambu", name: "Bambu Studio", available: true },
                  { id: "orca", name: "OrcaSlicer", available: true },
                ],
              },
        ),
    });
    const ui = await section();
    const picker = await ui.findByLabelText<HTMLSelectElement>("Local slicer");
    fireEvent.change(picker, { target: { value: "bambu" } });
    expect(picker.value).toBe("bambu");

    refresh = true;
    await act(() => queryClient.invalidateQueries({ queryKey: ["core", "slicer-instances"] }));
    await waitFor(() => expect(picker.value).toBe(""));
    expect(
      ui.getByText(/Your previously selected slicer is no longer available/).textContent,
    ).toBe(
      "Your previously selected slicer is no longer available. Choose an available local slicer, or use Download managed 3MF.",
    );
  });

  it("updates to a newly configured default when reopening Production with cached picker data", async () => {
    let pickerCalls = 0;
    let resolveReopenPicker: ((response: Response) => void) | null = null;
    const { fetchMock, router } = setup({
      picker: () => {
        pickerCalls += 1;
        if (pickerCalls === 1) {
          return json({
            default_instance_id: "orca",
            instances: [
              { id: "orca", name: "OrcaSlicer", available: true },
              { id: "prusa", name: "PrusaSlicer", available: true },
            ],
          });
        }
        return new Promise<Response>((resolve) => {
          resolveReopenPicker = resolve;
        });
      },
    });

    const firstVisit = await section();
    const firstPicker = await firstVisit.findByLabelText<HTMLSelectElement>("Local slicer");
    expect(firstPicker.value).toBe("orca");
    expect(firstVisit.getByText("Configured default: OrcaSlicer.").textContent).toBe(
      "Configured default: OrcaSlicer.",
    );

    await act(() => router.navigate("/type"));
    expect(screen.queryByRole("region", { name: "Managed Plates" })).toBeNull();

    await act(() => router.navigate("/builds/2/production"));
    const reopened = await section();
    const reopenedPicker = await reopened.findByLabelText<HTMLSelectElement>("Local slicer");
    expect(reopenedPicker.value).toBe("orca");
    expect(resolveReopenPicker).not.toBeNull();

    await act(async () => {
      resolveReopenPicker?.(
        json({
          default_instance_id: "prusa",
          instances: [
            { id: "orca", name: "OrcaSlicer", available: true },
            { id: "prusa", name: "PrusaSlicer", available: true },
          ],
        }),
      );
    });

    await waitFor(() => expect(reopenedPicker.value).toBe("prusa"));
    expect(reopened.getByText("Configured default: PrusaSlicer.").textContent).toBe(
      "Configured default: PrusaSlicer.",
    );

    fireEvent.click(reopened.getByRole("button", { name: "Send Plate 1 to slicer" }));
    await waitFor(() =>
      expect(reopened.getByRole("status").textContent).toBe(
        "Handed off Plate 1 to PrusaSlicer as revision-4-plate-2-abc123.3mf. Open or copy it in your slicer; no print was sent.",
      ),
    );
    expect(postedHandoffBodies(fetchMock)).toEqual([
      {
        plate_revision_id: 4,
        plate_ordinal: 1,
        instance_id: "prusa",
      },
    ]);
  });

  it("does not lock an absent default as an explicit choice, while preserving explicit blank selection", async () => {
    let defaultId: string | null = null;
    const { queryClient } = setup({
      picker: () =>
        json({
          default_instance_id: defaultId,
          instances: [
            { id: "orca", name: "OrcaSlicer", available: true },
            { id: "prusa", name: "PrusaSlicer", available: true },
          ],
        }),
    });

    const ui = await section();
    const picker = await ui.findByLabelText<HTMLSelectElement>("Local slicer");
    expect(picker.value).toBe("");

    defaultId = "prusa";
    await act(() => queryClient.invalidateQueries({ queryKey: ["core", "slicer-instances"] }));
    await waitFor(() => expect(picker.value).toBe("prusa"));

    fireEvent.change(picker, { target: { value: "" } });
    expect(picker.value).toBe("");

    await act(() => queryClient.invalidateQueries({ queryKey: ["core", "slicer-instances"] }));
    await waitFor(() => expect(picker.value).toBe(""));
  });

  it("clears preselected default instead of silently switching when a failed handoff refreshes to a different default", async () => {
    let refreshed = false;
    const { fetchMock } = setup({
      picker: () =>
        json(
          refreshed
            ? {
                default_instance_id: "prusa",
                instances: [
                  { id: "orca", name: "OrcaSlicer", available: false },
                  { id: "prusa", name: "PrusaSlicer", available: true },
                ],
              }
            : {
                default_instance_id: "orca",
                instances: [
                  { id: "orca", name: "OrcaSlicer", available: true },
                  { id: "prusa", name: "PrusaSlicer", available: true },
                ],
              },
        ),
      handoff: (body) => {
        const instanceId =
          typeof body === "object" &&
          body !== null &&
          "instance_id" in body &&
          typeof body.instance_id === "string"
            ? body.instance_id
            : null;
        if (instanceId === "orca") {
          refreshed = true;
          return problem(503, "slicer_instance_unavailable", "OrcaSlicer inbox is unavailable");
        }
        return json({
          instance_id: instanceId,
          filename: "revision-4-plate-1-deadbeef.3mf",
          already_delivered: false,
        });
      },
    });
    const ui = await section();
    const picker = await ui.findByLabelText<HTMLSelectElement>("Local slicer");
    expect(picker.value).toBe("orca");

    const sendPlate1 = ui.getByRole("button", { name: "Send Plate 1 to slicer" });
    fireEvent.click(sendPlate1);

    expect((await ui.findByRole("alert")).textContent).toBe("OrcaSlicer inbox is unavailable");
    await waitFor(() => expect(picker.value).toBe(""));
    expect(
      ui.getByText(/Your previously selected slicer is no longer available/).textContent,
    ).toBe(
      "Your previously selected slicer is no longer available. Choose an available local slicer, or use Download managed 3MF.",
    );
    expect(sendPlate1.getAttribute("aria-disabled")).toBe("true");
    expect(describedByText(sendPlate1)).toBe("Choose an available local slicer first.");

    fireEvent.click(sendPlate1);
    expect(postedHandoffBodies(fetchMock)).toEqual([
      {
        plate_revision_id: 4,
        plate_ordinal: 1,
        instance_id: "orca",
      },
    ]);

    fireEvent.change(picker, { target: { value: "prusa" } });
    expect(sendPlate1.getAttribute("aria-disabled")).toBeNull();
    fireEvent.click(sendPlate1);

    await waitFor(() =>
      expect(ui.getByRole("status").textContent).toBe(
        "Handed off Plate 1 to PrusaSlicer as revision-4-plate-1-deadbeef.3mf. Open or copy it in your slicer; no print was sent.",
      ),
    );
    expect(postedHandoffBodies(fetchMock)).toEqual([
      {
        plate_revision_id: 4,
        plate_ordinal: 1,
        instance_id: "orca",
      },
      {
        plate_revision_id: 4,
        plate_ordinal: 1,
        instance_id: "prusa",
      },
    ]);
  });

  it("reports handoff refusals and refreshes plates or picker when state changed", async () => {
    let platesRevision = 4;
    let pickerRefreshed = false;
    let mode: "conflict" | "stale_plate" | "stale_slicer" = "conflict";
    const { fetchMock } = setup({
      plates: () =>
        json({
          ...READY_PLATES,
          plate_revision_id: platesRevision,
          plate_revision_number: platesRevision === 4 ? 2 : 3,
        }),
      picker: () =>
        json(
          pickerRefreshed
            ? {
                default_instance_id: null,
                instances: [{ id: "orca", name: "OrcaSlicer", available: false }],
              }
            : {
                default_instance_id: "orca",
                instances: [{ id: "orca", name: "OrcaSlicer", available: true }],
              },
        ),
      handoff: () => {
        if (mode === "conflict") {
          return problem(
            409,
            "slicer_artifact_conflict",
            "The slicer inbox already contains a different artifact",
          );
        }
        if (mode === "stale_plate") {
          platesRevision = 5;
          return problem(409, "plate_revision_changed", "The managed Plate revision changed");
        }
        pickerRefreshed = true;
        return problem(503, "slicer_instance_unavailable", "Local slicer inbox is unavailable");
      },
    });
    const ui = await section();
    await ui.findByLabelText("Local slicer");

    fireEvent.click(ui.getByRole("button", { name: "Send Plate 1 to slicer" }));
    expect((await ui.findByRole("alert")).textContent).toBe(
      "The slicer inbox already contains a different artifact",
    );
    expect(postedHandoffBodies(fetchMock)).toHaveLength(1);

    mode = "stale_plate";
    fireEvent.click(ui.getByRole("button", { name: "Send Plate 1 to slicer" }));
    expect((await ui.findByRole("alert")).textContent).toBe(
      "The managed Plate revision changed",
    );
    await waitFor(() =>
      expect(ui.getByText("3", { selector: ".num" }).textContent).toBe("3"),
    );

    mode = "stale_slicer";
    fireEvent.click(ui.getByRole("button", { name: "Send Plate 1 to slicer" }));
    expect((await ui.findByRole("alert")).textContent).toBe("Local slicer inbox is unavailable");
    await waitFor(() =>
      expect(ui.getByText(/All configured local slicer inboxes are unavailable/).textContent).toBe(
        "All configured local slicer inboxes are unavailable. Download managed 3MF instead.",
      ),
    );
  });

  it("handles loading, empty_plan, setup, unplaced units, plates error retry, and offline states", async () => {
    setup({ plates: () => new Promise<Response>(() => {}) });
    const loadingUi = await section();
    expect(loadingUi.getByText("Loading managed Plates…").textContent).toBe(
      "Loading managed Plates…",
    );

    cleanup();
    const { fetchMock: emptyFetch } = setup({ plates: () => json({ kind: "empty_plan" }) });
    const emptyUi = await section();
    expect(
      (await emptyUi.findByText("Accept a Plan with included Parts to prepare managed Plates."))
        .textContent,
    ).toBe("Accept a Plan with included Parts to prepare managed Plates.");
    expect(emptyFetch.mock.calls.some(([path]) => path === "/api/v2/slicer-instances")).toBe(
      false,
    );

    cleanup();
    setup({
      plates: () => json({
          kind: "setup",
          basis: {
            profile_id: 2,
            plan_version: 1,
            plan_revision_id: 1,
            plan_revision_digest: "a".repeat(64),
            required_unit_mapping_digest: "b".repeat(64),
          },
          expected_plate_revision_id: null,
          printers: [],
          units: [],
        }),
    });
    const setupUi = await section();
    expect(
      (await setupUi.findByText("No managed Plates have been saved for the accepted Plan yet."))
        .textContent,
    ).toBe("No managed Plates have been saved for the accepted Plan yet.");

    cleanup();
    setup({
      plates: () => json({ ...READY_PLATES, unplaced: [{ token: "ppu_9" }] }),
    });
    const unplacedUi = await section();
    await unplacedUi.findByLabelText("Local slicer");
    expect(unplacedUi.getByRole("status").textContent).toBe(
      "1 unit is unplaced. Place every unit on a Plate before exporting or handing off to a slicer.",
    );
    expect(
      unplacedUi.getByRole("button", { name: "Download managed 3MF" }).getAttribute("aria-disabled"),
    ).toBe("true");
    expect(
      unplacedUi
        .getByRole("button", { name: "Send Plate 1 to slicer" })
        .getAttribute("aria-disabled"),
    ).toBe("true");

    cleanup();
    let failPlates = true;
    setup({
      plates: () =>
        failPlates ? problem(503, "busy", "Storage is busy") : json(READY_PLATES),
    });
    const errorUi = await section();
    expect((await errorUi.findByRole("alert")).textContent).toContain("Storage is busy");
    failPlates = false;
    fireEvent.click(errorUi.getByRole("button", { name: "Retry" }));
    expect(
      (await errorUi.findByRole("button", { name: "Download managed 3MF" })).getAttribute(
        "aria-disabled",
      ),
    ).toBeNull();

    cleanup();
    let down = false;
    vi.useFakeTimers({ shouldAdvanceTime: true });
    setup({
      healthResponse: () => (down ? Promise.reject(new TypeError("Failed to fetch")) : json(health("off"))),
    });
    const offlineUi = await section();
    await offlineUi.findByLabelText("Local slicer");
    down = true;
    await act(() => vi.advanceTimersByTimeAsync(31_000));
    const downloadBtn = offlineUi.getByRole("button", { name: "Download managed 3MF" });
    const handoffBtn = offlineUi.getByRole("button", { name: "Send Plate 1 to slicer" });
    await waitFor(() => expect(describedByText(downloadBtn)).toBe(OFFLINE_REASON));
    expect(downloadBtn.getAttribute("aria-disabled")).toBe("true");
    expect(handoffBtn.getAttribute("aria-disabled")).toBe("true");
    expect(describedByText(handoffBtn)).toBe(OFFLINE_REASON);
  }, 15_000);
});
