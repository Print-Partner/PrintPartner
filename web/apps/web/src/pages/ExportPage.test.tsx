// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { MemoryRouter, useNavigate, useSearchParams } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  defaultProductionSetup,
  parseRequiredUnitTokenContract,
  type AcceptedPlateExportRecord,
  type AcceptedPlateWorkspace,
  type ProductionPrinterAssignment,
  type ProductionRoute,
  type ProductionSelection,
  type RequiredUnitToken,
} from "@print-partner/contracts";
import type { PrinterCheckoffLink } from "../api/endpoints/checkoff";

const TOKEN_A = `ppu_${"a".repeat(32)}` as RequiredUnitToken;
const TOKEN_B = `ppu_${"b".repeat(32)}` as RequiredUnitToken;

const basis = {
  profile_id: 1,
  plan_version: 1,
  plan_revision_id: 5,
  plan_revision_digest: "0".repeat(64),
  required_unit_mapping_digest: "1".repeat(64),
};

const printer = {
  id: "printer-1",
  name: "Voron 350",
  model: "Voron 2.4",
  bed_width_um: 350_000,
  bed_depth_um: 350_000,
  bed_height_um: 330_000,
  margin_um: 4_000,
};

function unit(token: RequiredUnitToken) {
  return {
    token,
    object_name: `bracket__${token}`,
    filename: "bracket.stl",
    relative_path: "",
    source_directory: "",
    source_layer: "kit",
    role: "accent",
    filament_color_id: null,
    completed: false,
    x_um: 10_000,
    y_um: 10_000,
    width_um: 20_000,
    depth_um: 20_000,
    height_um: 20_000,
    placement: "auto" as const,
    pinned: false,
  };
}

const readyWorkspace = {
  kind: "ready",
  basis,
  plate_revision_id: 42,
  plate_revision_number: 2,
  arrange_undo_revision_id: null,
  printers: [printer],
  plates: [{ plate_id: "plate_1", ordinal: 1, printer, units: [unit(TOKEN_A), unit(TOKEN_B)] }],
  unplaced: [],
  unassigned: [],
} as unknown as AcceptedPlateWorkspace;

/** A Build with printers but no Plate revision yet, so a route switch loses nothing. */
const setupWorkspace = {
  kind: "setup",
  basis,
  expected_plate_revision_id: null,
  printers: [printer],
  units: [
    {
      token: TOKEN_A,
      object_name: `bracket__${TOKEN_A}`,
      filename: "bracket.stl",
      relative_path: "",
      source_directory: "",
      source_layer: "kit",
      role: "accent",
      filament_color_id: null,
      completed: false,
    },
  ],
} as unknown as AcceptedPlateWorkspace;

const state = {
  workspace: readyWorkspace as AcceptedPlateWorkspace | undefined,
  exportRecords: [] as AcceptedPlateExportRecord[],
  checkoffLinks: [] as PrinterCheckoffLink[],
  route: "plates" as ProductionRoute | null,
  printerAssignments: [] as ProductionPrinterAssignment[],
  selection: null as ProductionSelection | null,
  selectedTokens: null as ReadonlySet<RequiredUnitToken> | null,
  save: vi.fn<(patch: unknown) => Promise<unknown>>(),
};

vi.mock("../components/build/BuildSummaryHeader", () => ({
  default: () => <div data-testid="build-summary-header" />,
}));
vi.mock("../components/export/SlicerLinksPanel", () => ({
  default: () => <div data-testid="panel-slicer-links" />,
}));
vi.mock("../components/export/ProductionSelectionPanel", () => ({
  default: () => <div data-testid="panel-selection" />,
}));
vi.mock("../components/export/ProductionRulesPanel", () => ({
  default: () => <div data-testid="panel-rules" />,
}));
vi.mock("../components/export/SlicerHandoffPanel", () => ({
  default: () => <div data-testid="panel-handoff" />,
}));
vi.mock("../components/export/ExportActionCards", () => ({
  default: () => <div data-testid="panel-export-cards" />,
}));
vi.mock("../components/export/ExportRecentPanel", () => ({
  default: () => <div data-testid="panel-export-recent" />,
}));
vi.mock("../components/export/PartsManifestTransfer", () => ({
  default: () => <div data-testid="panel-manifest" />,
}));
vi.mock("../components/export/PrinterSendPanel", () => ({
  default: ({ onSlicedFileChange }: { onSlicedFileChange?: (file: { name: string }) => void }) => (
    <div data-testid="panel-send">
      <button onClick={() => onSlicedFileChange?.({ name: "build-one.gcode" })}>Choose test sliced file</button>
    </div>
  ),
}));
vi.mock("../components/export/PrinterSendQueuePanel", () => ({
  default: () => <div data-testid="panel-send-queue" />,
}));
vi.mock("../components/export/accepted-plates/AcceptedPlateSection", () => ({
  default: ({ view }: { view?: string }) => <div data-testid={`panel-plates-${view ?? "all"}`} />,
}));
vi.mock("../components/export/StlRoutePanel", () => ({
  default: () => <div data-testid="panel-stl" />,
}));
vi.mock("../components/share/ShareBuildExportDialog", () => ({ default: () => null }));

vi.mock("../hooks/useEngineHealth", () => ({
  useEngineHealth: () => ({ health: { ok: true }, error: null, loading: false }),
}));
vi.mock("../context/ProfileContext", () => ({
  useProfileSelection: () => {
    const [params] = useSearchParams();
    return {
      selectedProfileId: Number(params.get("profile")) || 1,
      profiles: [{ id: 1, name: "Voron 2.4 Workshop" }, { id: 2, name: "Second Build" }],
      loading: false,
      error: null,
      reloadProfiles: vi.fn(),
    };
  },
}));
vi.mock("../context/PlanWorkspaceContext", () => ({
  usePlanWorkspace: () => ({
    review: { part_groups: [] },
    refresh: vi.fn(),
    loading: false,
    error: null,
  }),
}));
vi.mock("../queries/sources", () => ({ useSourcesQuery: () => ({ data: [] }) }));
vi.mock("../queries/roleFilaments", () => ({
  useRoleFilamentsQuery: () => ({ data: [], error: null, refetch: vi.fn() }),
}));
vi.mock("../queries/acceptedPlates", () => ({
  useAcceptedPlateWorkspaceQuery: () => ({ data: state.workspace }),
  useAcceptedPlateExportJobsQuery: () => ({ data: state.exportRecords }),
}));
vi.mock("../components/export/useProductionCheckoffLinks", () => ({
  useProductionCheckoffLinks: () => ({ data: state.checkoffLinks, refetch: vi.fn() }),
}));
vi.mock("../components/export/useProductionSendFleet", () => ({
  useProductionSendFleet: () => ({ data: { sendCount: 1 } }),
}));
vi.mock("../hooks/useProductionSelection", () => ({
  useProductionSelection: (units: readonly { token: RequiredUnitToken }[]) => ({
    selection: state.selectedTokens ?? new Set(units.map((entry) => entry.token)),
    setSelection: vi.fn(),
    setupLoading: false,
    setupSaving: false,
    setupError: null,
  }),
}));
vi.mock("../queries/productionSetup", () => ({
  useProductionSetup: (profileId: number) => ({
    data: {
      ...defaultProductionSetup(profileId),
      route: state.route,
      printer_assignments: state.printerAssignments,
      ...(state.selection ? { selection: state.selection } : {}),
    },
    isPending: false,
    saving: false,
    save: state.save,
    saveError: null,
  }),
}));

const { default: ExportPage } = await import("./ExportPage");

function BuildSwitcher() {
  const navigate = useNavigate();
  return <button onClick={() => navigate("/export?profile=2")}>Switch to second Build</button>;
}

function renderAt(path: string) {
  return render(
    <MemoryRouter initialEntries={[path]}>
      <BuildSwitcher />
      <ExportPage />
    </MemoryRouter>,
  );
}

function exportRecord(): AcceptedPlateExportRecord {
  return {
    job_id: "job-1",
    kind: "export-accepted-plate-3mf",
    status: "done",
    message: "done",
    progress: 1,
    error: null,
    result: {
      format: "accepted-plate-export-job-v1",
      profile_id: 1,
      basis,
      plate_revision_id: 42,
      plate_revision_number: 2,
      layout_digest: "2".repeat(64),
      download_url: "/exports/a.3mf",
      manifest_download_url: "/exports/a.json",
      bundle_download_url: "/exports/a.zip",
      plates: [
        { plate_id: "plate_1", ordinal: 1, filename: "plate-1.3mf", download_url: "/exports/p1.3mf" },
      ],
    },
  } as AcceptedPlateExportRecord;
}

function checkoffLink(): PrinterCheckoffLink {
  return {
    id: "link-1",
    profile_id: 1,
    integration_id: "int-1",
    printer_id: "printer-1",
    host_name: "Voron 350",
    filename: "batch.gcode",
    units: [{ part_id: 1, unit_index: 0, object_name: `bracket__${TOKEN_A}` }],
    state: "awaiting_verify",
    saw_active: true,
    created_at: "2026-08-27T10:00:00.000Z",
  };
}

beforeEach(() => {
  state.workspace = readyWorkspace;
  state.exportRecords = [];
  state.checkoffLinks = [];
  state.route = "plates";
  state.printerAssignments = [];
  state.selection = null;
  state.selectedTokens = null;
  state.save = vi.fn(() => Promise.resolve(undefined));
});

afterEach(cleanup);

describe("ExportPage work packages", () => {
  it("clears the sliced file when switching Builds on the same route", async () => {
    state.exportRecords = [exportRecord()];
    renderAt("/export?profile=1");
    fireEvent.click(await screen.findByRole("button", { name: "Choose test sliced file" }));
    expect(screen.getByText("build-one.gcode is ready to send.")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Switch to second Build" }));

    expect(screen.queryByText("build-one.gcode is ready to send.")).toBeNull();
    expect(screen.getByText("Slice the exported files, then add the G-code here. You can come back later.")).toBeTruthy();
  });

  it("requires preparing Plates again when the previous batch contains an unselected unit", () => {
    state.selectedTokens = new Set([TOKEN_A]);
    renderAt("/export?profile=1");
    expect(screen.queryByTestId("panel-export-cards")).toBeNull();
    expect(screen.getByText("The selection changed. Prepare Plates again to export only the chosen units.")).toBeTruthy();
    expect(screen.getByRole("region", { name: /Next work package/ }).textContent).toContain("Preparing");
  });

  it("opens export for two selected copies while a completed third copy stays unassigned", () => {
    if (readyWorkspace.kind !== "ready") throw new Error("Expected prepared Plates");
    const completed = { ...unit(parseRequiredUnitTokenContract(`ppu_${"c".repeat(32)}`)), completed: true };
    state.workspace = { ...readyWorkspace, unassigned: [completed] };
    state.selectedTokens = new Set([TOKEN_A, TOKEN_B]);
    renderAt("/export?profile=1");
    expect(screen.getByTestId("panel-export-cards")).toBeTruthy();
    expect(screen.queryByText(/1 unit needs a printer/)).toBeNull();
    expect(screen.getByRole("region", { name: /Next work package/ }).textContent).toContain("Ready to slice");
  });

  it("shows the shared Build header and no numbered stage or step label", () => {
    renderAt("/export");
    expect(screen.getByTestId("build-summary-header")).toBeTruthy();
    expect(screen.queryByText("1. Parts")).toBeNull();
    expect(screen.queryByText("2. Plates & printers")).toBeNull();
    expect(screen.queryByText("4. Send G-code")).toBeNull();
  });

  it("names the Plate preparation sections without ordinals or step circles", () => {
    renderAt("/export?task=prepare-plates");
    expect(screen.getByRole("heading", { name: "Choose parts" })).toBeTruthy();
    expect(screen.queryByRole("navigation", { name: "Plate builder" })).toBeNull();
    const sections = screen.getByRole("navigation", { name: "Plate preparation sections" });
    for (const link of within(sections).getAllByRole("link")) {
      expect(link.textContent).not.toMatch(/^\s*\d/);
    }
  });

  it("names one work package status and lists the four resumable tasks", () => {
    renderAt("/export");
    expect(screen.getByText("Ready to slice")).toBeTruthy();
    const list = screen.getByLabelText("Create and slice your plates");
    for (const label of [
      "Prepare Plates",
      "Export for slicing",
      "Add sliced file",
      "Send or start",
    ]) {
      expect(within(list).getByText(label)).toBeTruthy();
    }
  });

  it("resumes at the first unfinished task when the URL carries no task", async () => {
    renderAt("/export");
    expect(screen.getByTestId("panel-handoff")).toBeTruthy();

    cleanup();
    state.exportRecords = [exportRecord()];
    renderAt("/export");
    expect(await screen.findByTestId("panel-send")).toBeTruthy();
    expect(screen.getByTestId("panel-send-queue")).toBeTruthy();
  });

  it("keeps the old numbered stage links working as aliases", async () => {
    renderAt("/export?stage=parts");
    const sections = screen.getByRole("navigation", { name: "Plate preparation sections" });
    expect(within(sections).getByRole("link", { name: /Parts.*2 selected/ }).getAttribute("href"))
      .toBe("#plate-builder-units");
    expect(within(sections).getByRole("link", { name: /Printers.*Assigned/ }).getAttribute("href"))
      .toBe("#plate-builder-printers");
    expect(within(sections).getByRole("link", { name: /Plate layout.*Revision 2/ }).getAttribute("href"))
      .toBe("#plate-builder-layout");
    expect(screen.getByTestId("panel-selection")).toBeTruthy();
    expect(screen.getByTestId("panel-plates-assign")).toBeTruthy();
    expect(screen.getByTestId("panel-plates-arrange")).toBeTruthy();

    cleanup();
    renderAt("/export?stage=plates");
    expect(screen.getByTestId("panel-selection")).toBeTruthy();
    expect(screen.getByTestId("panel-plates-assign")).toBeTruthy();
    expect(screen.getByTestId("panel-plates-arrange")).toBeTruthy();

    cleanup();
    renderAt("/export?stage=export");
    expect(screen.getByTestId("panel-handoff")).toBeTruthy();

    cleanup();
    state.exportRecords = [exportRecord()];
    renderAt("/export?stage=send");
    expect(await screen.findByTestId("panel-send")).toBeTruthy();
    expect(screen.getByTestId("panel-send-queue")).toBeTruthy();
  });

  it("opens the resume task and explains why when an old link points at a blocked task", () => {
    renderAt("/export?stage=send");
    expect(
      screen.getByText(/Send or start is not available yet\. Add a sliced file before you send\./),
    ).toBeTruthy();
    expect(screen.getByTestId("panel-handoff")).toBeTruthy();
  });

  it("lets the user jump to any available task and states why a blocked one is unavailable", () => {
    state.exportRecords = [];
    renderAt("/export");
    const list = screen.getByLabelText("Create and slice your plates");
    expect(within(list).getByText("Add a sliced file before you send.")).toBeTruthy();
    fireEvent.click(within(list).getByRole("button", { name: "Review Plates" }));
    expect(screen.getByTestId("panel-selection")).toBeTruthy();
    expect(screen.getByTestId("panel-plates-assign")).toBeTruthy();
    expect(screen.getByTestId("panel-plates-arrange")).toBeTruthy();
  });

  it("shows a sent package with its status and a route to Checkoff", () => {
    state.checkoffLinks = [checkoffLink()];
    renderAt("/export");
    const active = screen.getByLabelText("batch.gcode · Needs verification");
    expect(within(active).getByText("Needs verification")).toBeTruthy();
    expect(within(active).getByRole("link", { name: "Verify in Checkoff" }).getAttribute("href"))
      .toBe("/progress?profile=1");
  });

  it("keeps Send open for the remaining units when one of three was recorded", async () => {
    const tokenC = `ppu_${"c".repeat(32)}` as RequiredUnitToken;
    if (readyWorkspace.kind !== "ready") throw new Error("expected ready plates");
    const plate = readyWorkspace.plates[0];
    if (!plate) throw new Error("expected a plate");
    state.workspace = {
      ...readyWorkspace,
      plates: [{ ...plate, units: [unit(TOKEN_A), unit(TOKEN_B), unit(tokenC)] }],
    };
    state.exportRecords = [exportRecord()];
    state.checkoffLinks = [{
      ...checkoffLink(),
      units: [{ part_id: 1, unit_index: 0, object_name: `bracket__${TOKEN_A}_id_0_copy_0` }],
    }];
    renderAt("/export");
    fireEvent.click(await screen.findByRole("button", { name: "Choose test sliced file" }));
    expect(screen.getByText("Send the file to a printer, or start the print now.")).toBeTruthy();
    expect(screen.queryByText("This file is at a printer. Track it above and verify it in Checkoff.")).toBeNull();
    expect(screen.getByTestId("panel-send")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Change production method" })).toBeNull();

    cleanup();
    renderAt("/export");
    expect(screen.queryByText("This file is at a printer. Track it above and verify it in Checkoff.")).toBeNull();
    expect(screen.getByText(/A file is already at a printer, so the route stays as it is/)).toBeTruthy();
    expect(screen.getByText("Available once a sliced file is added.")).toBeTruthy();
  });

  it("completes Send when decorated labels across links cover every unit", () => {
    const tokenC = `ppu_${"c".repeat(32)}` as RequiredUnitToken;
    if (readyWorkspace.kind !== "ready") throw new Error("expected ready plates");
    const plate = readyWorkspace.plates[0];
    if (!plate) throw new Error("expected a plate");
    state.workspace = {
      ...readyWorkspace,
      plates: [{ ...plate, units: [unit(TOKEN_A), unit(TOKEN_B), unit(tokenC)] }],
    };
    state.exportRecords = [exportRecord()];
    const recorded = (id: string, objectName: string): PrinterCheckoffLink => ({
      ...checkoffLink(),
      id,
      units: [{ part_id: 1, unit_index: 0, object_name: objectName }],
    });
    state.checkoffLinks = [
      recorded("link-a", `bracket__${TOKEN_A}_id_0_copy_0`),
      recorded("link-b", `bracket__${TOKEN_B}__instance_1`),
      recorded("link-c", `bracket__${tokenC} (instance 2)`),
    ];
    renderAt("/export");
    expect(screen.getByText("This file is at a printer. Track it above and verify it in Checkoff.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Change production method" })).toBeNull();
  });

  it("keeps Send open when a finished unit is chosen again", async () => {
    if (readyWorkspace.kind !== "ready") throw new Error("expected ready plates");
    const plate = readyWorkspace.plates[0];
    if (!plate) throw new Error("expected a plate");
    const finished = { ...unit(TOKEN_A), completed: true };
    state.workspace = {
      ...readyWorkspace,
      plates: [{ ...plate, units: [finished] }],
    };
    state.exportRecords = [exportRecord()];
    state.selectedTokens = new Set([TOKEN_A]);
    state.checkoffLinks = [{ ...checkoffLink(), state: "verified" }];
    renderAt("/export");
    fireEvent.click(await screen.findByRole("button", { name: "Choose test sliced file" }));
    expect(screen.getByText("Send the file to a printer, or start the print now.")).toBeTruthy();
    expect(screen.queryByText("This file is at a printer. Track it above and verify it in Checkoff.")).toBeNull();

    cleanup();
    state.checkoffLinks = [
      { ...checkoffLink(), state: "verified" },
      {
        ...checkoffLink(),
        id: "link-2",
        state: "watching",
        saw_active: false,
        filename: "replacement.gcode",
      },
    ];
    renderAt("/export");
    fireEvent.click(await screen.findByRole("button", { name: "Choose test sliced file" }));
    expect(screen.getByText("This file is at a printer. Track it above and verify it in Checkoff.")).toBeTruthy();
  });

  it("blocks every task with a reason when the Build has no Required units", () => {
    state.workspace = { kind: "empty_plan" };
    renderAt("/export");
    expect(
      screen.getByText("Choose the parts to print on Plan before preparing work."),
    ).toBeTruthy();
  });
});

describe("ExportPage route question", () => {
  const chooseRoute = (name: RegExp) => fireEvent.click(screen.getByRole("radio", { name }));
  const continueOn = () => fireEvent.click(screen.getByRole("button", { name: "Continue" }));

  it("removes a previous Build's route failure and retry after switching Builds", async () => {
    state.route = null;
    const firstSave = vi.fn(() => Promise.reject(new Error("First Build save failed")));
    state.save = firstSave;
    renderAt("/export?profile=1");
    chooseRoute(/Generate 3MF plates/);
    continueOn();
    expect((await screen.findByRole("alert")).textContent).toContain("First Build save failed");

    state.save = vi.fn(() => Promise.resolve(undefined));
    fireEvent.click(screen.getByRole("button", { name: "Switch to second Build" }));

    expect(screen.queryByText(/First Build save failed/)).toBeNull();
    expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
    chooseRoute(/Download sorted STL files/);
    continueOn();
    await waitFor(() => expect(state.save).toHaveBeenCalledExactlyOnceWith({ kind: "set_route", route: "stl" }));
    expect(firstSave).toHaveBeenCalledTimes(1);
  });

  it("ignores a route failure that arrives after switching Builds", async () => {
    state.route = null;
    let rejectSave: ((reason: Error) => void) | undefined;
    state.save = vi.fn(() => new Promise((_resolve, reject) => { rejectSave = reject; }));
    renderAt("/export?profile=1");
    chooseRoute(/Generate 3MF plates/);
    continueOn();
    state.save = vi.fn(() => Promise.resolve(undefined));
    fireEvent.click(screen.getByRole("button", { name: "Switch to second Build" }));

    if (!rejectSave) throw new Error("First Build save did not start");
    await act(async () => rejectSave?.(new Error("Late first Build failure")));

    expect(screen.queryByText(/Late first Build failure/)).toBeNull();
    expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
  });

  it("asks the question and shows no task list until the Build has a route", () => {
    state.route = null;
    renderAt("/export");
    expect(screen.getByText("What should PrintPartner prepare?")).toBeTruthy();
    expect(screen.queryByLabelText("Create and slice your plates")).toBeNull();
    // ARIA radios rather than `<input type="radio">`, so the answer is read the
    // way an assistive technology reads it.
    expect(screen.getAllByRole("radio").length).toBeGreaterThan(0);
    expect(screen.queryAllByRole("radio", { checked: true })).toHaveLength(0);
  });

  it("will not continue without an answer", () => {
    state.route = null;
    renderAt("/export");
    continueOn();
    expect(screen.getByText("Select what PrintPartner should prepare")).toBeTruthy();
    expect(state.save).not.toHaveBeenCalled();
  });

  it("saves the answer and touches nothing else in the setup", async () => {
    state.route = null;
    renderAt("/export");
    chooseRoute(/Download sorted STL files/);
    continueOn();
    await waitFor(() => expect(state.save).toHaveBeenCalledWith({
      kind: "set_route",
      route: "stl",
    }));
  });

  it("keeps a failed answer on screen with an inline Retry, not a toast", async () => {
    state.route = null;
    state.save = vi.fn(() => Promise.reject(new Error("Engine offline")));
    renderAt("/export");
    chooseRoute(/Generate 3MF plates/);
    continueOn();
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Engine offline");
    expect(
      screen.getByRole("radio", { name: /Generate 3MF plates/, checked: true }),
    ).toBeTruthy();

    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(state.save).toHaveBeenCalledTimes(2));
    expect(state.save.mock.calls).toEqual([
      [{ kind: "set_route", route: "plates" }],
      [{ kind: "set_route", route: "plates" }],
    ]);
    expect(screen.getByRole("alert").textContent).toContain("Engine offline");
  });

  it("shows only the unit-files tasks on the unit-files route", () => {
    state.route = "stl";
    renderAt("/export");
    const list = screen.getByLabelText("Choose and download STL files");
    expect(within(list).getByText("Choose parts")).toBeTruthy();
    expect(within(list).getByText("Download sorted STL files")).toBeTruthy();
    for (const absent of ["Prepare Plates", "Export for slicing", "Add sliced file", "Send or start"]) {
      expect(within(list).queryByText(absent)).toBeNull();
    }
    expect(screen.getByTestId("panel-stl")).toBeTruthy();
    expect(screen.getByText("Ready to download")).toBeTruthy();
  });

  it("hands Builds with the former record route over to Checkoff", () => {
    state.route = "external";
    renderAt("/export");
    expect(screen.getByRole("heading", { name: "Already printed these parts?" })).toBeTruthy();
    expect(screen.queryByText(/now belong|Production now prepares/)).toBeNull();
    expect(screen.queryByLabelText("Add each manually prepared print")).toBeNull();
    expect(
      screen.getByRole("link", { name: "Add a past print in Checkoff" }).getAttribute("href"),
    ).toBe("/progress?profile=1&add=past-print");
  });

  it("names the chosen route above the tasks with a Change link", () => {
    renderAt("/export");
    expect(screen.getByText("Generate 3MF plates")).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Change production method" }),
    ).toBeTruthy();
  });

  it("changes route at once when no Plate work is in the way", async () => {
    state.workspace = setupWorkspace;
    renderAt("/export");
    fireEvent.click(screen.getByRole("button", { name: "Change production method" }));
    chooseRoute(/Download sorted STL files/);
    continueOn();
    await waitFor(() => expect(state.save).toHaveBeenCalledWith({
      kind: "set_route",
      route: "stl",
    }));
    expect(screen.queryByText("This work package will stop using:")).toBeNull();
  });

  it("names the Plate work it steps away from before changing route", async () => {
    state.printerAssignments = [
      { token: TOKEN_A, printer_id: "printer-1" },
      { token: TOKEN_B, printer_id: "printer-1" },
    ];
    renderAt("/export");
    fireEvent.click(screen.getByRole("button", { name: "Change production method" }));
    chooseRoute(/Download sorted STL files/);
    continueOn();

    expect(state.save).not.toHaveBeenCalled();
    expect(screen.getByText("This work package will stop using:")).toBeTruthy();
    expect(screen.getByText("Plate revision 2, 1 Plate")).toBeTruthy();
    expect(screen.getByText("Printer assignments for 2 Required units")).toBeTruthy();
    expect(screen.getByText("Your 2 chosen Required units")).toBeTruthy();
    expect(screen.getByText(/Nothing is deleted/)).toBeTruthy();

    fireEvent.click(
      screen.getByRole("button", { name: 'Change to "Download sorted STL files"' }),
    );
    await waitFor(() => expect(state.save).toHaveBeenCalledWith({
      kind: "set_route",
      route: "stl",
    }));
  });

  it("leaves the route alone when the operator keeps it", () => {
    state.printerAssignments = [{ token: TOKEN_A, printer_id: "printer-1" }];
    renderAt("/export");
    fireEvent.click(screen.getByRole("button", { name: "Change production method" }));
    chooseRoute(/Download sorted STL files/);
    continueOn();
    fireEvent.click(screen.getByRole("button", { name: "Keep this route" }));
    expect(state.save).not.toHaveBeenCalled();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("asks for the first method when a recorded print exists and no route is saved", async () => {
    state.route = null;
    state.checkoffLinks = [checkoffLink()];
    renderAt("/export");
    expect(screen.queryByText(/A file is already at a printer, so the route stays as it is/)).toBeNull();
    chooseRoute(/Generate 3MF plates/);
    continueOn();
    await waitFor(() => expect(state.save).toHaveBeenCalledWith({
      kind: "set_route",
      route: "plates",
    }));
  });

  it("saves the displayed package before the route when it differs from the stored one", async () => {
    if (setupWorkspace.kind !== "setup") throw new Error("expected setup");
    const open = setupWorkspace.units[0];
    if (!open) throw new Error("expected a unit");
    state.workspace = {
      ...setupWorkspace,
      units: [open, { ...open, token: TOKEN_B, object_name: `bracket__${TOKEN_B}` }],
    };
    state.selection = { mode: "custom", selected_unit_tokens: [TOKEN_A, TOKEN_B] };
    state.selectedTokens = new Set([TOKEN_B]);
    renderAt("/export");
    fireEvent.click(screen.getByRole("button", { name: "Change production method" }));
    chooseRoute(/Download sorted STL files/);
    continueOn();
    await waitFor(() => expect(state.save).toHaveBeenCalledTimes(2));
    expect(state.save.mock.calls).toEqual([
      [{
        kind: "set_selection",
        selection: { mode: "custom", selected_unit_tokens: [TOKEN_B] },
      }],
      [{ kind: "set_route", route: "stl" }],
    ]);
  });

  it("closes an open plates method question when the current package becomes locked", () => {
    const view = renderAt("/export");
    fireEvent.click(screen.getByRole("button", { name: "Change production method" }));
    expect(screen.getByRole("button", { name: "Continue" })).toBeTruthy();
    expect(state.save).not.toHaveBeenCalled();

    state.checkoffLinks = [checkoffLink()];
    view.rerender(
      <MemoryRouter initialEntries={["/export"]}>
        <BuildSwitcher />
        <ExportPage />
      </MemoryRouter>,
    );

    expect(screen.queryByRole("button", { name: "Continue" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Change production method" })).toBeNull();
    expect(screen.getByText(/A file is already at a printer, so the route stays as it is/)).toBeTruthy();
    expect(state.save).not.toHaveBeenCalled();
  });

  it("makes the route read-only after a send and points at Checkoff", () => {
    state.checkoffLinks = [checkoffLink()];
    renderAt("/export");
    expect(
      screen.queryByRole("button", { name: "Change production method" }),
    ).toBeNull();
    const line = screen.getByText(/A file is already at a printer, so the route stays as it is/);
    expect(within(line).getByRole("link", { name: "Checkoff" }).getAttribute("href")).toBe(
      "/progress?profile=1",
    );
  });

  it("keeps a past file that names no Required unit from locking the method or completing Send", () => {
    state.checkoffLinks = [{
      ...checkoffLink(),
      filename: "shop-floor.gcode",
      units: [{ part_id: 1, unit_index: 0, object_name: "shop-floor.gcode" }],
    }];
    renderAt("/export");
    expect(screen.getByRole("button", { name: "Change production method" })).toBeTruthy();
    expect(screen.queryByText(/A file is already at a printer, so the route stays as it is/)).toBeNull();
    expect(screen.getByText("shop-floor.gcode")).toBeTruthy();
    expect(screen.queryByText("This file is at a printer. Track it above and verify it in Checkoff.")).toBeNull();
    expect(screen.getByText("Available once a sliced file is added.")).toBeTruthy();
  });

  it("keeps a locked external Build on the Checkoff note instead of a method change", () => {
    state.route = "external";
    state.checkoffLinks = [checkoffLink()];
    renderAt("/export");
    expect(screen.queryByRole("button", { name: "Choose a Production method" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Continue" })).toBeNull();
    const line = screen.getByText(/A file is already at a printer, so the route stays as it is/);
    expect(within(line).getByRole("link", { name: "Checkoff" }).getAttribute("href")).toBe(
      "/progress?profile=1",
    );
    expect(screen.getByRole("link", { name: "Add a past print in Checkoff" })).toBeTruthy();
    expect(state.save).not.toHaveBeenCalled();
  });

  it("closes an open external method question when the current package becomes locked", async () => {
    state.route = "external";
    state.save = vi.fn(() => Promise.reject(new Error("offline")));
    const view = renderAt("/export");
    fireEvent.click(screen.getByRole("button", { name: "Choose a Production method" }));
    fireEvent.click(screen.getByRole("radio", { name: /Generate 3MF plates/ }));
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    expect(await screen.findByRole("button", { name: "Retry" })).toBeTruthy();

    state.checkoffLinks = [checkoffLink()];
    view.rerender(
      <MemoryRouter initialEntries={["/export"]}>
        <BuildSwitcher />
        <ExportPage />
      </MemoryRouter>,
    );

    expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Continue" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Choose a Production method" })).toBeNull();
    expect(screen.getByText(/A file is already at a printer, so the route stays as it is/)).toBeTruthy();
    expect(state.save).toHaveBeenCalledTimes(1);
  });

  it("lets a legacy external Build choose a method after a past file that names no Required unit", () => {
    state.route = "external";
    state.checkoffLinks = [{
      ...checkoffLink(),
      filename: "shop-floor.gcode",
      units: [],
      unlabeled_names: ["shop-floor.gcode"],
    }];
    renderAt("/export");
    expect(screen.getByRole("button", { name: "Choose a Production method" })).toBeTruthy();
    expect(screen.getByText("shop-floor.gcode")).toBeTruthy();
    expect(screen.queryByText(/A file is already at a printer, so the route stays as it is/)).toBeNull();
  });

  it("shows no tabs and no step count on any route", () => {
    for (const route of ["plates", "stl", "external"] as const) {
      cleanup();
      state.route = route;
      renderAt("/export");
      expect(screen.queryAllByRole("tab")).toHaveLength(0);
      expect(screen.queryByText(/step \d/i)).toBeNull();
      expect(screen.queryByText(/\bStage \d\b/)).toBeNull();
    }
  });
});
