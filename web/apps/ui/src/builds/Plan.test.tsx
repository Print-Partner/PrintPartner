import type {
  BuildHeaderView,
  DraftAcceptPreview,
  DraftHeaderView,
  DraftWorkspace,
  Health,
} from "@print-partner/rust-client";
import { focusManager, onlineManager, type QueryClient } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { redirectServers } from "../core/redirectServers.test-utils";
import { clickAt, newPlace } from "../frame/clickAt.test-utils";
import { OFFLINE_REASON } from "../frame/connection";
import { routes } from "../routes";
import type { PlanData } from "./plan";
import { DRAFT_OPEN, DRAFT_UNREAD, NO_DRAFT, PLATES_CLEARED } from "./planCopy";

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
const problem = (status: number, code: string) =>
  new Response(
    JSON.stringify({ type: "urn:print-partner:problem:conflict", title: "Conflict", status, code }),
    {
      status,
      headers: { "content-type": "application/problem+json" },
    },
  );

const health = (orders: "on" | "off"): Health => ({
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
  modules: [
    orders === "on"
      ? { module: "orders", state: "on" }
      : { module: "orders", state: "off", reason: "default_off" },
    { module: "farm", state: "off", reason: "default_off" },
    { module: "spoolman", state: "off", reason: "default_off" },
  ],
});

const DIGEST = "a".repeat(64);
const BASE = { revision_id: 4, plan_version: 3 };
const BUILD = { name: "Bracket kit", order_number: "PO-7", customer: null, due_date: null };
const DRAFT = {
  draft_id: 9,
  state: "open",
  lifecycle_version: 2,
  snapshot_digest: DIGEST,
  base: BASE,
};

const part = (id: number, filename: string, included: boolean, override: number | null) => ({
  draft_part_id: id,
  base_revision_part_id: id,
  part_key: filename,
  filename,
  relative_path: `stl/${filename}`,
  source_layer: "base:Kit",
  role: "primary",
  quantity_inferred: 2,
  quantity_override: override,
  quantity_effective: override ?? 2,
  included,
});

const workspace = (draft = DRAFT): DraftWorkspace => ({
  profile_id: 2,
  draft,
  parts: [part(11, "bracket.stl", true, null), part(12, "gear.stl", false, 4)],
  diff: { base_is_current: true, added: [], removed: [], changed: [] },
  reconciliation: { kind: "ready", reused_units: 6, new_units: 0, surplus_units: 0 },
});

const overridden = (quantity: number): DraftWorkspace => ({
  ...workspace(),
  parts: [part(11, "bracket.stl", true, quantity), part(12, "gear.stl", false, 4)],
});

const draftHeader = (version: number | null): DraftHeaderView => ({
  draft_id: 9,
  build: BUILD,
  draft:
    version === null
      ? null
      : {
          header: { ...BUILD, name: "Bracket kit v2", customer: "Acme" },
          header_version: version,
          updated_at: "2026-11-07T00:00:00.000Z",
        },
});

const buildHeader: BuildHeaderView = { build: BUILD, base: BASE };

const unitRef = (filename: string, index: number) => ({
  token: `ppu_${String(index).padStart(32, "0")}`,
  filename,
  unit_index: index,
  printed: true,
  assembled: false,
});

const preview = (
  version: number,
  blocked = false,
): Extract<DraftAcceptPreview, { kind: "changed" }> => ({
  kind: "changed",
  revision: {
    draft_id: 9,
    expected_snapshot_digest: DIGEST,
    expected_lifecycle_version: 2,
    expected_base: BASE,
    expected_header_version: version,
  },
  snapshot: {
    saved_before_accept: true,
    detail: "Print Partner saves a snapshot of the accepted Plan before it accepts this draft.",
  },
  changes: {
    fields: [
      {
        draft_part_id: 12,
        filename: "gear.stl",
        field: "quantity_override",
        old: null,
        new: { kind: "integer", value: 4 },
      },
    ],
    header: [{ field: "name", old: "Bracket kit", new: "Bracket kit v2" }],
    inputs: [],
    parts_added: [],
    parts_removed: [],
    required_units: { added: [], removed: [], printed_affected: [unitRef("gear.stl", 0)] },
    plates: {
      cleared: [{ plate_id: "plate_1", ordinal: 1, printer_name: "Voron 2.4", unit_count: 3 }],
    },
    stock: { kind: "off" },
    duplicate_orders: [{ profile_id: 5, name: "Other kit", order_number: "PO-7" }],
    production: null,
    blocked_by: blocked ? [{ kind: "print_job", operation_id: "op-1", state: "running" }] : [],
  },
});

const RECEIPT = {
  profile_id: 2,
  draft_id: 9,
  revision_id: 5,
  plan_version: 4,
  draft_lifecycle_version: 3,
  revision_digest: "b".repeat(64),
  required_unit_mapping_digest: "c".repeat(64),
  applied_at: "2026-11-07T00:00:00.000Z",
};

type Init = RequestInit | undefined;
type Handler = (path: string, init: Init) => Response | Promise<Response> | undefined;

interface Core {
  open?: boolean;
  version?: number | null;
  orders?: "on" | "off";
  write?: Handler;
  preview?: () => Response | Promise<Response>;
  draft?: () => DraftWorkspace;
}

/** A fake core: the Plan reads for Build 2, and `write` for anything else. */
function core({
  open = true,
  version = 1,
  orders = "on",
  write,
  preview: read,
  draft = workspace,
}: Core = {}) {
  return vi.fn((path: string, init?: RequestInit) => {
    const answer = (): Response | Promise<Response> => {
      if (path === "/health") return json(health(orders));
      const written = init?.method && init.method !== "GET" ? write?.(path, init) : undefined;
      if (written) return written;
      if (path === "/api/v2/plans/2/drafts") {
        return json({ profile_id: 2, drafts: open ? [DRAFT] : [] });
      }
      if (path === "/api/v2/plans/2/drafts/header" && !init?.method) return json(buildHeader);
      if (path === "/api/v2/plans/2/drafts/9") return json(draft());
      if (path === "/api/v2/plans/2/drafts/9/header") return json(draftHeader(version));
      if (path === "/api/v2/plans/2/drafts/9/accept-preview") {
        return read ? read() : json(preview(version ?? 0));
      }
      return json({ type: "about:blank", title: "Not Found", status: 404 }, 404);
    };
    return Promise.resolve(answer());
  });
}

function renderAt(fetchImpl: ReturnType<typeof core>) {
  vi.stubGlobal("fetch", fetchImpl);
  const router = createMemoryRouter(routes, { initialEntries: ["/builds/2/plan"] });
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({
    queries: { ...queryClient.getDefaultOptions().queries, retryDelay: 0 },
    mutations: { ...queryClient.getDefaultOptions().mutations, retryDelay: 0 },
  });
  render(<App router={router} queryClient={queryClient} />);
  return queryClient;
}

const writes = (fetchMock: ReturnType<typeof core>) =>
  fetchMock.mock.calls
    .filter(([, init]) => init?.method && init.method !== "GET")
    .map(([path, init]) => ({
      path,
      method: init!.method,
      key: new Headers(init!.headers).get("idempotency-key"),
      body: JSON.parse(String(init!.body)),
    }));

const field = (name: string) => screen.getByRole<HTMLInputElement>("textbox", { name });

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("Plan refresh after Source changes", () => {
  const draftsPath = "/api/v2/plans/2/drafts";
  const refreshPath = `${draftsPath}/9/refresh`;
  const savePath = `${draftsPath}/save`;
  const successor = {
    ...DRAFT,
    draft_id: 17,
    lifecycle_version: 0,
    snapshot_digest: "b".repeat(64),
  };
  const refreshed = {
    ...workspace(successor),
    parts: [part(21, "renamed-bracket.stl", true, null), part(22, "gear.stl", false, 4)],
  };

  function setup(answer: Handler, readSuccessor?: () => Response) {
    const original = core();
    let currentSuccessor = refreshed;
    let madeSuccessor = false;
    let originalHeaderVersion = 1;
    const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
      if (path === savePath) {
        if (!madeSuccessor) return problem(409, "inputs_changed");
        const { decisions } = JSON.parse(String(init?.body));
        currentSuccessor = {
          ...refreshed,
          parts: [part(21, "renamed-bracket.stl", true, decisions[0].value), refreshed.parts[1]!],
        };
        return json({
          receipt: {
            profile_id: 2,
            draft_id: 17,
            reconciliation_id: 1,
            snapshot_digest: successor.snapshot_digest,
            saved_at: "2026-11-07T00:00:00.000Z",
          },
          workspace: currentSuccessor,
        });
      }
      if (path === refreshPath) {
        const response = await answer(path, init);
        if (response) return response;
        madeSuccessor = true;
        return json({ source_draft_id: 9, successor_draft_id: 17 });
      }
      if (path === `${draftsPath}/9/header`) return json(draftHeader(originalHeaderVersion));
      if (path === draftsPath && madeSuccessor) {
        return json({ profile_id: 2, drafts: [{ ...DRAFT, draft_id: 88 }, successor] });
      }
      if (path === `${draftsPath}/17`) return readSuccessor?.() ?? json(currentSuccessor);
      if (path === `${draftsPath}/17/header`) return json({ ...draftHeader(1), draft_id: 17 });
      return original(path, init);
    });
    const client = renderAt(fetchMock);
    return {
      client,
      fetchMock,
      changeHeader: () => {
        originalHeaderVersion = 8;
      },
    };
  }

  const quantity = (name: string) =>
    screen.getByRole<HTMLInputElement>("textbox", { name: new RegExp(`Quantity of ${name}`) });
  const click = (name: string) => fireEvent.click(screen.getByRole("button", { name }));
  const tab = async (name: string) => {
    fireEvent.click(screen.getByRole("link", { name }));
    await screen.findByRole("heading", { name });
  };
  const type = (input: HTMLInputElement, value: string) =>
    fireEvent.change(input, { target: { value } });
  const staleSave = async () => {
    await screen.findByRole("textbox", { name: /Quantity of bracket/ });
    type(quantity("bracket"), "7");
    fireEvent.blur(quantity("bracket"));
    await screen.findByRole("button", { name: "Refresh from Sources" });
  };

  it("keeps an edit refused for another draft through a refresh", async () => {
    let answer = () => {};
    let open = false;
    const { client, fetchMock } = setup(() => undefined);
    await screen.findByText(DRAFT_OPEN);
    const inner = fetchMock.getMockImplementation()!;
    fetchMock.mockImplementation(async (path, init) => {
      if (!open && path === draftsPath && !init?.method) return json({ profile_id: 2, drafts: [] });
      if (path === `${draftsPath}/header` && init?.method) {
        return new Promise<Response>((done) => {
          answer = () => done(problem(409, "draft_changed"));
        });
      }
      return inner(path, init);
    });
    await act(() => client.refetchQueries({ queryKey: ["core", "plan", 2] }));
    fireEvent.click(await screen.findByRole("button", { name: "Start a draft" }));
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
    type(field("Name"), "Typed meanwhile");
    fireEvent.blur(field("Name"));
    open = true;
    await act(() => client.refetchQueries({ queryKey: ["core", "plan", 2] }));
    answer();
    await screen.findByText(/ot saved.*: Name: Typed meanwhile/);
    await staleSave();
    await screen.findByText(/ot saved.*: Name: Typed meanwhile/);
    click("Refresh from Sources");
    await screen.findByText("Draft refreshed from current Sources.");
    const kept = screen.getByRole("button", { name: "Dismiss unsaved edits" }).closest("section")!;
    expect(within(kept).getAllByRole("listitem").map((item) => item.textContent)).toEqual([
      "stl/bracket.stl quantity: 7",
      "Name: Typed meanwhile",
    ]);
  });

  it("refreshes the observed draft, keeps unsaved text, and saves a correction on the exact successor", async () => {
    const { client, fetchMock } = setup(() => undefined);
    await screen.findByText(DRAFT_OPEN);
    type(field("Customer"), "Typed customer");
    await staleSave();
    expect(screen.getByText(/Sources changed since this draft/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Review and accept" })).toBeNull();
    expect(quantity("bracket").readOnly).toBe(true);
    expect(writes(fetchMock).map((write) => write.path)).toEqual([savePath]);

    click("Refresh from Sources");
    await screen.findByText("Draft refreshed from current Sources.");
    expect(writes(fetchMock)[1]).toMatchObject({
      path: refreshPath,
      body: { expected_draft: DRAFT, expected_header_version: 1 },
    });
    expect(screen.getByText("stl/bracket.stl quantity: 7")).toBeTruthy();
    expect(screen.getByText("Customer: Typed customer")).toBeTruthy();
    expect(field("Customer").value).toBe("Acme");
    await tab("Sources");
    await tab("Plan");
    expect(screen.getByText("stl/bracket.stl quantity: 7")).toBeTruthy();
    await act(async () => {
      await client.refetchQueries({ queryKey: ["core", "plan", 2] });
    });
    expect(fetchMock.mock.calls.some(([path]) => path === `${draftsPath}/88`)).toBe(false);

    type(quantity("renamed-bracket"), "7");
    fireEvent.blur(quantity("renamed-bracket"));
    await screen.findByText(/Saved to the draft/);
    expect(writes(fetchMock)).toHaveLength(3);
    expect(writes(fetchMock)[2]).toMatchObject({
      path: savePath,
      body: {
        expected_draft: successor,
        decisions: [{ value: 7, target: { relative_path: "stl/renamed-bracket.stl" } }],
      },
    });
    expect(
      fetchMock.mock.calls.some(([path]) => /accept-preview|reconciliation|\/apply$/.test(path)),
    ).toBe(false);
  });

  it("keeps the old workspace and pending values when a saved choice cannot carry", async () => {
    const { fetchMock } = setup(() => problem(422, "merge_conflicts"));
    await staleSave();
    click("Refresh from Sources");
    await screen.findByText(/Some saved Part choices could not be carried/);
    expect(quantity("bracket").value).toBe("7");
    expect(screen.queryByRole("textbox", { name: /Quantity of renamed-bracket/ })).toBeNull();
    const draftReads = () => fetchMock.mock.calls.filter(([path]) => path === draftsPath).length;
    const before = draftReads();
    await tab("Sources");
    expect(screen.queryByRole("button", { name: "Refresh from Sources" })).toBeNull();
    await tab("Plan");
    await screen.findByText(/Some saved Part choices could not be carried/);
    expect(quantity("bracket").value).toBe("7");
    expect(quantity("bracket").readOnly).toBe(true);
    expect(draftReads()).toBe(before);
    expect(writes(fetchMock).map((write) => write.path)).toEqual([savePath, refreshPath]);
  });

  it("keeps an inclusion edit queued behind the stale save without sending it", async () => {
    const { fetchMock } = setup(() => undefined);
    await screen.findByRole("textbox", { name: /Quantity of bracket/ });
    type(quantity("bracket"), "7");
    fireEvent.blur(quantity("bracket"));
    fireEvent.click(screen.getByRole("checkbox", { name: "Include bracket.stl" }));

    await screen.findByRole("button", { name: "Refresh from Sources" });
    expect(screen.getByText("Unsaved: Exclude")).toBeTruthy();
    expect(writes(fetchMock).map((write) => write.path)).toEqual([savePath]);
    click("Refresh from Sources");
    await screen.findByText("stl/bracket.stl: Exclude");
    expect(writes(fetchMock).map((write) => write.path)).toEqual([savePath, refreshPath]);
  });

  it("reads the current header explicitly before retrying a concurrent-change refusal", async () => {
    let rejected = false;
    const { changeHeader, fetchMock } = setup(() => {
      if (rejected) return undefined;
      rejected = true;
      return problem(409, "header_changed");
    });
    await staleSave();
    changeHeader();
    click("Refresh from Sources");
    await screen.findByRole("button", { name: "Check current draft" });
    expect(quantity("bracket").value).toBe("7");
    click("Check current draft");
    await screen.findByText(/Draft checked/);
    expect(writes(fetchMock)).toHaveLength(2);
    click("Refresh from Sources");
    await screen.findByText("Draft refreshed from current Sources.");
    const [, first, second] = writes(fetchMock);
    expect(second!.key).not.toBe(first!.key);
    expect(second!.body).toEqual({ expected_draft: DRAFT, expected_header_version: 8 });
  });

  it("replays an unconfirmed write only on request, then retries only the successor reads", async () => {
    let sends = 0;
    let reads = 0;
    const { fetchMock } = setup(
      () => (sends++ === 0 ? problem(503, "outcome_unknown") : undefined),
      () => (reads++ === 0 ? problem(401, "not_authenticated") : json(refreshed)),
    );
    await staleSave();
    click("Refresh from Sources");
    await screen.findByRole("button", { name: "Check refresh" });
    expect(writes(fetchMock)).toHaveLength(2);
    expect(quantity("bracket").value).toBe("7");

    await tab("Sources");
    await tab("Plan");
    click("Check refresh");
    await screen.findByRole("button", { name: "Load refreshed draft" });
    expect(screen.getByRole("link", { name: "sign in" })).toBeTruthy();
    expect(writes(fetchMock)).toHaveLength(3);
    expect(writes(fetchMock)[2]).toEqual(writes(fetchMock)[1]);
    expect(quantity("bracket").value).toBe("7");

    click("Load refreshed draft");
    await screen.findByText("Draft refreshed from current Sources.");
    expect(writes(fetchMock)).toHaveLength(3);
  });
});

describe("Order fields in the Accept gate", () => {
  it("creates a draft from order edits and previews all three saved fields", async () => {
    let saved: DraftHeaderView["draft"] = null;
    const inner = core({ open: false });
    const fetchMock = vi.fn((path: string, init?: RequestInit) => {
      if (path === "/api/v2/plans/2/drafts/header" && init?.method === "PUT") {
        saved = {
          header: JSON.parse(String(init.body)).header,
          header_version: 1,
          updated_at: "2026-11-11T00:00:00.000Z",
        };
        return Promise.resolve(
          json({
            receipt: { ...RECEIPT, header: saved },
            header: { draft_id: 9, build: BUILD, draft: saved },
          }),
        );
      }
      if (saved) {
        if (path === "/api/v2/plans/2/drafts")
          return Promise.resolve(json({ ...workspace(), drafts: [DRAFT] }));
        if (path === "/api/v2/plans/2/drafts/9/header")
          return Promise.resolve(json({ draft_id: 9, build: BUILD, draft: saved }));
        if (path.endsWith("/accept-preview")) {
          const result = preview(1);
          result.changes.header = [
            { field: "order_number", old: BUILD.order_number, new: saved.header.order_number },
            { field: "customer", old: null, new: saved.header.customer },
            { field: "due_date", old: null, new: saved.header.due_date },
          ];
          return Promise.resolve(json(result));
        }
      }
      return inner(path, init);
    });
    renderAt(fetchMock);
    await screen.findByText(NO_DRAFT);
    fireEvent.change(field("Order number"), { target: { value: "PO-42" } });
    fireEvent.change(field("Customer"), { target: { value: "Synthetic customer" } });
    const due = screen.getByLabelText("Due date");
    fireEvent.change(due, { target: { value: "2026-12-15" } });
    fireEvent.blur(due);
    await screen.findByText(/Saved to the draft/);
    expect(writes(fetchMock)).toHaveLength(1);
    expect(writes(fetchMock)[0]!.body).toEqual({
      expected_base: BASE,
      expected_draft: null,
      expected_header_version: null,
      header: {
        ...BUILD,
        order_number: "PO-42",
        customer: "Synthetic customer",
        due_date: "2026-12-15",
      },
    });
    await screen.findByText(DRAFT_OPEN);
    fireEvent.click(screen.getByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog");
    for (const [label, value] of [
      ["Order number", "PO-42"],
      ["Customer", "Synthetic customer"],
      ["Due date", "2026-12-15"],
    ]) {
      const row = await within(gate).findByRole("row", { name: new RegExp(label!) });
      expect(within(row).getByText(value!)).toBeTruthy();
    }
    expect(writes(fetchMock)).toHaveLength(1);
  });

  it.each(["preview", "accept"])(
    "names every holding Build in a duplicate-order %s refusal",
    async (stage) => {
      const refusal = () =>
        json(
          { code: "duplicate_order", builds: [{ name: "Other kit" }, { name: "Spare kit" }] },
          409,
        );
      const fetchMock = core({
        preview: stage === "preview" ? refusal : undefined,
        write: (path) => (path.endsWith("/apply") ? refusal() : undefined),
      });
      renderAt(fetchMock);
      fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
      const gate = await screen.findByRole("dialog");
      if (stage === "accept") {
        await within(gate).findByText(/Print Partner saves a snapshot/);
        fireEvent.click(within(gate).getByRole("button", { name: /^Accept$/ }));
      }
      const alert = await within(gate).findByRole("alert");
      expect(alert.textContent).toContain("Order already held by: Other kit, Spare kit");
      expect(writes(fetchMock)).toHaveLength(stage === "accept" ? 1 : 0);
      if (stage === "preview") {
        expect(
          within(gate)
            .getByRole("button", { name: /^Accept$/ })
            .getAttribute("aria-disabled"),
        ).toBe("true");
        // A refusal that names no Build IDs gives the option nothing to copy.
        expect(within(gate).queryByRole("button", { name: /Start an experiment/ })).toBeNull();
      }
    },
  );
});

describe("UI7-02 duplicate order experiment option", () => {
  const COPY = { build_id: 77, parent_build_id: 5, draft_id: 31 };
  const duplicates = (fetchMock: ReturnType<typeof core>) =>
    writes(fetchMock).filter((w) => w.path.endsWith("/duplicate"));
  const openGate = async () => {
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    return screen.findByRole("dialog");
  };

  it("starts an experiment from the Build listed under Duplicate orders", async () => {
    const fetchMock = core({
      write: (path) => (path.endsWith("/duplicate") ? json(COPY, 201) : undefined),
    });
    renderAt(fetchMock);
    const gate = await openGate();
    expect(await within(gate).findByText("Order PO-7 is also on Other kit")).toBeTruthy();
    expect(
      within(gate).getByRole<HTMLInputElement>("textbox", { name: "Experiment name" }).value,
    ).toBe("Other kit experiment");
    fireEvent.click(
      within(gate).getByRole("button", { name: "Start an experiment from Other kit" }),
    );
    const done = await within(gate).findByText(/as an experiment of Other kit/);
    expect(done.getAttribute("role")).toBe("status");
    expect(done.textContent).toContain(
      "Started Other kit experiment as an experiment of Other kit. It has a draft of Other kit's Accepted Plan. This draft is unchanged.",
    );
    expect(
      within(gate).getByRole("link", { name: "Open Other kit experiment" }).getAttribute("href"),
    ).toBe("/builds/77/plan");
    expect(writes(fetchMock)).toEqual([
      {
        path: "/api/v2/plans/5/duplicate",
        method: "POST",
        key: null,
        body: { name: "Other kit experiment" },
      },
    ]);
  });

  it("says so when the holding Build has no Accepted Plan to copy", async () => {
    const fetchMock = core({
      write: (path) =>
        path.endsWith("/duplicate") ? json({ ...COPY, draft_id: null }, 201) : undefined,
    });
    renderAt(fetchMock);
    const gate = await openGate();
    expect(
      (await within(gate).findByText(/start an experiment from the Build that holds it/))
        .textContent,
    ).toContain("otherwise it starts with no draft");
    fireEvent.click(
      within(gate).getByRole("button", { name: "Start an experiment from Other kit" }),
    );
    const done = await within(gate).findByText(/as an experiment of Other kit/);
    expect(done.textContent).toContain(
      "Other kit has no Accepted Plan, so the experiment has no draft yet.",
    );
    expect(done.textContent).not.toContain("It has a draft");
    expect(
      within(gate).getByRole("link", { name: "Open Other kit experiment" }).getAttribute("href"),
    ).toBe("/builds/77/plan");
  });

  it("offers each holding Build from a duplicate-order refusal and sends the chosen name", async () => {
    const fetchMock = core({
      preview: () =>
        json(
          {
            code: "duplicate_order",
            order_number: "PO-7",
            builds: [
              { profile_id: 5, name: "Other kit", order_number: "PO-7" },
              { profile_id: 6, name: "Spare kit", order_number: "po-7" },
            ],
          },
          409,
        ),
      write: (path) =>
        path.endsWith("/duplicate") ? json({ ...COPY, parent_build_id: 6 }, 201) : undefined,
    });
    renderAt(fetchMock);
    const gate = await openGate();
    const from = await within(gate).findByRole<HTMLSelectElement>("combobox", {
      name: "Start from",
    });
    const name = within(gate).getByRole<HTMLInputElement>("textbox", { name: "Experiment name" });
    expect(name.value).toBe("Other kit experiment");
    fireEvent.change(from, { target: { value: "6" } });
    expect(name.value).toBe("Spare kit experiment");
    fireEvent.change(name, { target: { value: "  Spare kit, lighter infill  " } });
    fireEvent.click(
      within(gate).getByRole("button", { name: "Start an experiment from Spare kit" }),
    );
    await within(gate).findByText(/as an experiment of Spare kit/);
    expect(duplicates(fetchMock)).toEqual([
      {
        path: "/api/v2/plans/6/duplicate",
        method: "POST",
        key: null,
        body: { name: "Spare kit, lighter infill" },
      },
    ]);
    expect(
      within(gate)
        .getByRole("button", { name: /^Accept$/ })
        .getAttribute("aria-disabled"),
    ).toBe("true");
  });

  it("refuses a blank name before sending", async () => {
    const fetchMock = core();
    renderAt(fetchMock);
    const gate = await openGate();
    const name = await within(gate).findByRole<HTMLInputElement>("textbox", {
      name: "Experiment name",
    });
    fireEvent.change(name, { target: { value: "   " } });
    const start = within(gate).getByRole("button", { name: "Start an experiment from Other kit" });
    expect(start.getAttribute("aria-disabled")).toBe("true");
    expect(within(gate).getByText("An experiment needs a name.")).toBeTruthy();
    fireEvent.click(start);
    expect(duplicates(fetchMock)).toHaveLength(0);
  });

  it("keeps the suggested name within the core's limit for a long holder name", async () => {
    // "🧵" is one code point and two UTF-16 units; the core counts code points.
    const long = "🧵".repeat(4090);
    const held = preview(1);
    held.changes.duplicate_orders = [{ profile_id: 5, name: long, order_number: "PO-7" }];
    const fetchMock = core({
      preview: () => json(held),
      write: (path) => (path.endsWith("/duplicate") ? json(COPY, 201) : undefined),
    });
    renderAt(fetchMock);
    const gate = await openGate();
    const name = await within(gate).findByRole<HTMLInputElement>("textbox", {
      name: "Experiment name",
    });
    expect(Array.from(name.value)).toHaveLength(4096);
    expect(name.value).toBe("🧵".repeat(4085) + " experiment");
    fireEvent.click(within(gate).getByRole("button", { name: /^Start an experiment from/ }));
    await within(gate).findByText(/as an experiment of/);
    expect(Array.from(duplicates(fetchMock)[0]!.body.name as string)).toHaveLength(4096);
  });

  it("refuses a name over the core's limit before sending", async () => {
    const fetchMock = core();
    renderAt(fetchMock);
    const gate = await openGate();
    const name = await within(gate).findByRole<HTMLInputElement>("textbox", {
      name: "Experiment name",
    });
    const start = within(gate).getByRole("button", { name: "Start an experiment from Other kit" });
    fireEvent.change(name, { target: { value: ` ${"🧵".repeat(4096)} ` } });
    expect(start.getAttribute("aria-disabled")).toBeNull();
    fireEvent.change(name, { target: { value: "🧵".repeat(4097) } });
    expect(start.getAttribute("aria-disabled")).toBe("true");
    expect(
      within(gate).getByText("An experiment name can have at most 4,096 characters."),
    ).toBeTruthy();
    fireEvent.click(start);
    expect(duplicates(fetchMock)).toHaveLength(0);
  });

  it("says when the name is taken", async () => {
    const fetchMock = core({
      write: (path) =>
        path.endsWith("/duplicate") ? problem(409, "duplicate_build_name") : undefined,
    });
    renderAt(fetchMock);
    const gate = await openGate();
    fireEvent.click(
      await within(gate).findByRole("button", { name: "Start an experiment from Other kit" }),
    );
    const alert = await within(gate).findByRole("alert");
    expect(alert.textContent).toBe("Another Build already has this name. Choose a different name.");
  });

  it("never resends after an unknown outcome, because a resend could copy twice", async () => {
    const fetchMock = core({
      write: (path) =>
        path.endsWith("/duplicate")
          ? json({ type: "about:blank", title: "Internal Server Error", status: 500 }, 500)
          : undefined,
    });
    renderAt(fetchMock);
    const gate = await openGate();
    fireEvent.click(
      await within(gate).findByRole("button", { name: "Start an experiment from Other kit" }),
    );
    const alert = await within(gate).findByRole("alert");
    expect(alert.textContent).toBe(
      "The core could not confirm the experiment. Check the Builds list before you try again.",
    );
    expect(duplicates(fetchMock)).toHaveLength(1);
  });

  it("sends at once while the browser reports offline, never queueing the copy for later", async () => {
    const fetchMock = core({
      write: (path) => (path.endsWith("/duplicate") ? json(COPY, 201) : undefined),
    });
    renderAt(fetchMock);
    const gate = await openGate();
    const start = await within(gate).findByRole("button", {
      name: "Start an experiment from Other kit",
    });
    onlineManager.setOnline(false);
    try {
      fireEvent.click(start);
      await within(gate).findByText(/as an experiment of Other kit/);
      expect(duplicates(fetchMock)).toHaveLength(1);
    } finally {
      onlineManager.setOnline(true);
    }
  });

  it("offers no experiment when no other Build holds the order", async () => {
    const clean = preview(1);
    clean.changes.duplicate_orders = [];
    renderAt(core({ preview: () => json(clean) }));
    const gate = await openGate();
    expect(await within(gate).findByText("No other Build has this order number.")).toBeTruthy();
    expect(within(gate).queryByRole("button", { name: /Start an experiment/ })).toBeNull();
  });
});

describe("UI6-01 Plan edits autosave to the draft", () => {
  it("saves a header edit to the open draft, naming the draft and header it read", async () => {
    const fetchMock = core({
      write: (path) =>
        path === "/api/v2/plans/2/drafts/header"
          ? json({
              receipt: { profile_id: 2, draft_id: 9, header: draftHeader(2).draft },
              header: draftHeader(2),
            })
          : undefined,
    });
    renderAt(fetchMock);
    const name = await screen.findByRole<HTMLInputElement>("textbox", { name: "Name" });
    expect(name.value).toBe("Bracket kit v2");
    expect(field("Customer").value).toBe("Acme");
    fireEvent.change(name, { target: { value: "  Bracket kit v3 " } });
    fireEvent.keyDown(name, { key: "Enter" });
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
    const [sent] = writes(fetchMock);
    expect(sent).toMatchObject({ path: "/api/v2/plans/2/drafts/header", method: "PUT" });
    expect(sent!.key).toMatch(/\S/);
    expect(sent!.body).toEqual({
      expected_base: BASE,
      expected_draft: DRAFT,
      expected_header_version: 1,
      header: { name: "Bracket kit v3", order_number: "PO-7", customer: "Acme", due_date: null },
    });
    expect(writes(fetchMock).some((w) => w.path.endsWith("/apply"))).toBe(false);
  });

  it("keeps a typed header value on the page when its save and the refetch answer 401", async () => {
    // As with a real ended session: the write answers 401, then so does every read,
    // including the Plan refetch that follows the failed save.
    let signedOut = false;
    const plan = core({
      write: (path) => {
        if (path !== "/api/v2/plans/2/drafts/header") return undefined;
        signedOut = true;
        return json({ detail: "refused" }, 401);
      },
    });
    const fetchMock = vi.fn((path: string, init?: RequestInit) =>
      signedOut && path !== "/health"
        ? Promise.resolve(json({ detail: "refused" }, 401))
        : plan(path, init),
    ) as unknown as ReturnType<typeof core>;
    renderAt(fetchMock);
    const name = await screen.findByRole<HTMLInputElement>("textbox", { name: "Name" });
    fireEvent.change(name, { target: { value: "Bracket kit v3" } });
    fireEvent.keyDown(name, { key: "Enter" });
    const link = await screen.findByRole("link", { name: "sign in" });
    expect(link.closest("p")?.textContent).toBe(
      "You were signed out, and this change is not saved. Copy it before you sign in.",
    );
    expect(link.getAttribute("href")).toBe("/login?next=%2Fbuilds%2F2%2Fplan");
    // The refetch's 401s arrived too; the Plan and the typed value stay.
    await waitFor(() =>
      expect(
        fetchMock.mock.calls.filter(([path, init]) => !init?.method && path !== "/health").length,
      ).toBeGreaterThan(4),
    );
    expect(screen.queryByRole("heading", { name: "Sign in" })).toBeNull();
    expect(field("Name").value).toBe("Bracket kit v3");
    expect(writes(fetchMock)).toHaveLength(1);
  });

  it("keeps a field being typed while an earlier field's save lands", async () => {
    let saved = draftHeader(1);
    let release = () => {};
    const inner = core();
    const fetchMock = vi.fn((path: string, init?: RequestInit) => {
      if (path === "/api/v2/plans/2/drafts/9/header") return Promise.resolve(json(saved));
      if (path !== "/api/v2/plans/2/drafts/header" || init?.method !== "PUT") {
        return inner(path, init);
      }
      const header = JSON.parse(String(init.body)).header;
      const next = {
        ...saved,
        draft: { ...saved.draft!, header, header_version: saved.draft!.header_version + 1 },
      };
      return new Promise<Response>((resolve) => {
        release = () => {
          saved = next;
          resolve(
            json({ receipt: { profile_id: 2, draft_id: 9, header: next.draft }, header: next }),
          );
        };
      });
    });
    renderAt(fetchMock as unknown as ReturnType<typeof core>);
    const name = await screen.findByRole<HTMLInputElement>("textbox", { name: "Name" });
    fireEvent.change(name, { target: { value: "Bracket kit v3" } });
    fireEvent.keyDown(name, { key: "Enter" });
    await waitFor(() =>
      expect(writes(fetchMock as unknown as ReturnType<typeof core>)).toHaveLength(1),
    );
    fireEvent.change(field("Customer"), { target: { value: "Beta" } });
    act(() => release());
    await screen.findByText(/Saved to the draft/);
    expect(field("Name").value).toBe("Bracket kit v3");
    expect(field("Customer").value).toBe("Beta");
    fireEvent.blur(field("Customer"));
    await waitFor(() =>
      expect(writes(fetchMock as unknown as ReturnType<typeof core>)).toHaveLength(2),
    );
    act(() => release());
    expect(writes(fetchMock as unknown as ReturnType<typeof core>)[1]!.body).toMatchObject({
      expected_header_version: 2,
      header: { name: "Bracket kit v3", customer: "Beta" },
    });
  });

  it("Start a draft right after an edit sends the edit once, not the accepted header", async () => {
    let release = () => {};
    const fetchMock = core({
      open: false,
      write: () =>
        new Promise<Response>((resolve) => {
          release = () =>
            resolve(
              json({
                receipt: { profile_id: 2, draft_id: 9, header: draftHeader(1).draft },
                header: draftHeader(1),
              }),
            );
        }),
    });
    renderAt(fetchMock);
    const name = await screen.findByRole<HTMLInputElement>("textbox", { name: "Name" });
    fireEvent.change(name, { target: { value: "Bracket kit v3" } });
    fireEvent.blur(name);
    fireEvent.click(screen.getByRole("button", { name: "Start a draft" }));
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
    act(() => release());
    await screen.findByText(/Saved to the draft/);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(writes(fetchMock).map((w) => w.body.header.name)).toEqual(["Bracket kit v3"]);
  });

  it("opens the gate only after a save started by leaving a field has landed", async () => {
    let release = () => {};
    const fetchMock = core({
      write: (path) =>
        path === "/api/v2/plans/2/drafts/header"
          ? new Promise<Response>((resolve) => {
              release = () =>
                resolve(
                  json({
                    receipt: { profile_id: 2, draft_id: 9, header: draftHeader(2).draft },
                    header: draftHeader(2),
                  }),
                );
            })
          : undefined,
    });
    renderAt(fetchMock);
    const name = await screen.findByRole<HTMLInputElement>("textbox", { name: "Name" });
    fireEvent.change(name, { target: { value: "Bracket kit v3" } });
    fireEvent.blur(name);
    fireEvent.click(screen.getByRole("button", { name: "Review and accept" }));
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
    const previews = () =>
      fetchMock.mock.calls.filter(([path]) => String(path).endsWith("/accept-preview")).length;
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(previews()).toBe(0);
    act(() => release());
    await screen.findByRole("dialog", { name: "Accept this draft" });
    expect(previews()).toBeGreaterThan(0);
  });

  it("sends a field changed back to its saved value while an earlier save is running", async () => {
    let saved = draftHeader(1);
    const releases: (() => void)[] = [];
    const inner = core();
    const fetchMock = vi.fn((path: string, init?: RequestInit) => {
      if (path === "/api/v2/plans/2/drafts/9/header") return Promise.resolve(json(saved));
      if (path !== "/api/v2/plans/2/drafts/header" || init?.method !== "PUT") {
        return inner(path, init);
      }
      const header = JSON.parse(String(init.body)).header;
      return new Promise<Response>((resolve) => {
        releases.push(() => {
          const version = saved.draft!.header_version + 1;
          saved = { ...saved, draft: { ...saved.draft!, header, header_version: version } };
          resolve(
            json({ receipt: { profile_id: 2, draft_id: 9, header: saved.draft }, header: saved }),
          );
        });
      });
    });
    const calls = fetchMock as unknown as ReturnType<typeof core>;
    renderAt(calls);
    const customer = await screen.findByRole<HTMLInputElement>("textbox", { name: "Customer" });
    fireEvent.change(customer, { target: { value: "Beta" } });
    fireEvent.blur(customer);
    await waitFor(() => expect(writes(calls)).toHaveLength(1));
    fireEvent.change(customer, { target: { value: "Acme" } });
    fireEvent.blur(customer);
    act(() => releases.shift()!());
    await waitFor(() => expect(writes(calls)).toHaveLength(2));
    act(() => releases.shift()!());
    await screen.findByText(/Saved to the draft/);
    await waitFor(() => expect(saved.draft!.header_version).toBe(3));
    expect(writes(calls).map((w) => w.body.header.customer)).toEqual(["Beta", "Acme"]);
    expect(field("Customer").value).toBe("Acme");
  });

  it("retries a refused header save on the next blur, even while a Part write runs", async () => {
    const puts: string[] = [];
    const held: (() => void)[] = [];
    const fetchMock = core({
      write: (path, init) => {
        if (path === "/api/v2/plans/2/drafts/header") {
          puts.push(JSON.parse(String(init!.body)).header.name);
          return problem(409, "header_changed");
        }
        const receipt = {
          profile_id: 2,
          draft_id: 9,
          reconciliation_id: 1,
          snapshot_digest: DIGEST,
          saved_at: "2026-11-07T00:00:00.000Z",
        };
        return new Promise<Response>((resolve) => {
          held.push(() => resolve(json({ receipt, workspace: workspace() })));
        });
      },
    });
    renderAt(fetchMock);
    const name = await screen.findByRole<HTMLInputElement>("textbox", { name: "Name" });
    fireEvent.change(name, { target: { value: "Bracket kit v3" } });
    fireEvent.blur(name);
    await screen.findByText(/Not saved/);
    fireEvent.click(screen.getByRole("checkbox", { name: "Include gear.stl" }));
    await waitFor(() => expect(writes(fetchMock).some((w) => w.path.endsWith("/save"))).toBe(true));
    fireEvent.blur(field("Name"));
    act(() => held.splice(0).forEach((release) => release()));
    await waitFor(() => expect(puts).toEqual(["Bracket kit v3", "Bracket kit v3"]));
  });

  it("toggles Included from the last click while the first toggle is saving", async () => {
    const held: (() => void)[] = [];
    const fetchMock = core({
      write: (path) =>
        path === "/api/v2/plans/2/drafts/save"
          ? new Promise<Response>((resolve) => {
              held.push(() =>
                resolve(
                  json({
                    receipt: {
                      profile_id: 2,
                      draft_id: 9,
                      reconciliation_id: 1,
                      snapshot_digest: DIGEST,
                      saved_at: "2026-11-07T00:00:00.000Z",
                    },
                    workspace: workspace(),
                  }),
                ),
              );
            })
          : undefined,
    });
    renderAt(fetchMock);
    const box = await screen.findByRole<HTMLInputElement>("checkbox", { name: "Include gear.stl" });
    expect(box.checked).toBe(false);
    fireEvent.click(box);
    await waitFor(() => expect(box.checked).toBe(true));
    fireEvent.click(box);
    await waitFor(() => expect(box.checked).toBe(false));
    act(() => held.splice(0).forEach((release) => release()));
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(2));
    act(() => held.splice(0).forEach((release) => release()));
    expect(writes(fetchMock).map((w) => w.body.decisions[0].value)).toEqual([true, false]);
  });

  it("shows the saved Included value after a refused toggle, even while a later save runs", async () => {
    const fetchMock = core({
      write: (path) => {
        if (path === "/api/v2/plans/2/drafts/save") return problem(409, "draft_changed");
        if (path === "/api/v2/plans/2/drafts/header") return new Promise<Response>(() => {});
        return undefined;
      },
    });
    renderAt(fetchMock);
    const box = await screen.findByRole<HTMLInputElement>("checkbox", { name: "Include gear.stl" });
    fireEvent.click(box);
    await screen.findByText(
      "Not saved: The draft changed somewhere else. The latest draft is shown; make the change again.",
    );
    expect(screen.queryByText(/preview/)).toBeNull();
    await waitFor(() => expect(box.checked).toBe(false));
    fireEvent.change(field("Name"), { target: { value: "Bracket kit v3" } });
    fireEvent.blur(field("Name"));
    await waitFor(() => expect(writes(fetchMock).some((w) => w.method === "PUT")).toBe(true));
    await screen.findByText(/Saving to the draft/);
    expect(box.checked).toBe(false);
  });

  it("keeps naming an edit that failed after another edit saves", async () => {
    const receipt = {
      profile_id: 2,
      draft_id: 9,
      reconciliation_id: 1,
      snapshot_digest: DIGEST,
      saved_at: "2026-11-07T00:00:00.000Z",
    };
    const fetchMock = core({
      write: (path) => {
        if (path === "/api/v2/plans/2/drafts/header") return problem(409, "header_changed");
        if (path === "/api/v2/plans/2/drafts/save")
          return json({ receipt, workspace: workspace() });
        return undefined;
      },
    });
    renderAt(fetchMock);
    const name = await screen.findByRole<HTMLInputElement>("textbox", { name: "Name" });
    fireEvent.change(name, { target: { value: "Bracket kit v3" } });
    fireEvent.blur(name);
    await screen.findByText(/Not saved/);
    fireEvent.click(screen.getByRole("checkbox", { name: "Include gear.stl" }));
    await screen.findByText(
      "Saved to the draft. The Build changes only when you accept. Still not saved: Name: Bracket kit v3. Make the change again.",
    );
    // Set back to the saved name, there is nothing left to save.
    fireEvent.change(name, { target: { value: "Bracket kit v2" } });
    fireEvent.blur(name);
    await screen.findByText("Saved to the draft. The Build changes only when you accept.");
    expect(writes(fetchMock).filter((w) => w.method === "PUT")).toHaveLength(1);
  });

  it("does not call an edit lost when the Plan shows that it landed", async () => {
    const parts = workspace().parts;
    let gear = false;
    const fetchMock = core({
      draft: () => ({
        ...workspace(),
        parts: [parts[0]!, { ...parts[1]!, included: gear }],
      }),
      write: (path, init) => {
        if (path !== "/api/v2/plans/2/drafts/save") return undefined;
        const [decision] = JSON.parse(String(init!.body)).decisions;
        if (decision.kind === "set_included") {
          // It commits, but no answer ever arrives.
          gear = true;
          return Promise.reject(new TypeError("Failed to fetch"));
        }
        return json({
          receipt: {
            profile_id: 2,
            draft_id: 9,
            reconciliation_id: 1,
            snapshot_digest: DIGEST,
            saved_at: "2026-11-07T00:00:00.000Z",
          },
          workspace: { ...workspace(), parts: [parts[0]!, { ...parts[1]!, included: true }] },
        });
      },
    });
    const client = renderAt(fetchMock);
    const include = await screen.findByRole<HTMLInputElement>("checkbox", {
      name: "Include gear.stl",
    });
    fireEvent.click(include);
    await screen.findByText(/^Save not confirmed/);
    await waitFor(() => expect(include.checked).toBe(true));
    const quantity = field("Quantity of bracket.stl, blank for 2 from the Source");
    fireEvent.change(quantity, { target: { value: "5" } });
    fireEvent.blur(quantity);
    await screen.findByText("Saved to the draft. The Build changes only when you accept.");
    // Another window excludes the Part later. That is not this window's lost edit.
    gear = false;
    await act(() => client.refetchQueries({ queryKey: ["core", "plan", 2] }));
    await waitFor(() => expect(include.checked).toBe(false));
    expect(screen.queryByText(/Still not saved/)).toBeNull();
  });

  describe("a lost edit against another draft or an old answer", () => {
    const receipt = {
      profile_id: 2,
      draft_id: 9,
      reconciliation_id: 1,
      snapshot_digest: DIGEST,
      saved_at: "2026-11-07T00:00:00.000Z",
    };
    const reread = (client: QueryClient) =>
      act(() => client.refetchQueries({ queryKey: ["core", "plan", 2] }));
    const setQuantity = (value: string) => {
      const box = field("Quantity of bracket.stl, blank for 2 from the Source");
      fireEvent.change(box, { target: { value } });
      fireEvent.blur(box);
    };
    const gearIncluded = () =>
      screen.getByRole<HTMLInputElement>("checkbox", { name: "Include gear.stl" });
    const withGear = (base: ReturnType<typeof workspace>, gear: object) => ({
      ...base,
      parts: [base.parts[0]!, { ...base.parts[1]!, ...gear }],
    });
    /** Reads answer with draft 17 while `replaced` says so, and with draft 9 otherwise. */
    const twoDrafts = (
      replaced: () => boolean,
      next: ReturnType<typeof workspace>,
      base: ReturnType<typeof core>,
    ) =>
      vi.fn((path: string, init?: RequestInit) => {
        const read = replaced() && !init?.method;
        if (read && path.endsWith("/drafts")) {
          return Promise.resolve(json({ profile_id: 2, drafts: [next.draft, DRAFT] }));
        }
        if (read && path.endsWith("/drafts/17")) return Promise.resolve(json(next));
        if (read && path.endsWith("/drafts/17/header")) {
          return Promise.resolve(json({ ...draftHeader(1), draft_id: 17 }));
        }
        return base(path, init);
      });
    const decisionOf = (init?: RequestInit) => JSON.parse(String(init!.body)).decisions[0];

    it("sends an edit to the draft on screen, not to one that was only read so far", async () => {
      let replaced = false;
      let answer = () => {};
      const next = withGear(workspace({ ...DRAFT, draft_id: 17 }), { draft_part_id: 991 });
      const fetchMock = twoDrafts(
        () => replaced,
        next,
        core({
          write: (_path, init) =>
            decisionOf(init).kind === "set_quantity_override"
              ? new Promise((done) => (answer = () => done(problem(409, "draft_changed"))))
              : json({ receipt: { ...receipt, draft_id: 17 }, workspace: next }),
        }),
      );
      const client = renderAt(fetchMock);
      await screen.findByText(DRAFT_OPEN);
      setQuantity("6");
      await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
      const include = gearIncluded();
      replaced = true;
      // Not in act(): the click lands after the read and before the screen shows it.
      await client.refetchQueries({ queryKey: ["core", "plan", 2] });
      expect(
        client.getQueryData<PlanData>(["core", "plan", 2])!.draft!.workspace.draft.draft_id,
      ).toBe(17);
      fireEvent.click(include);
      expect(client.isMutating()).toBe(2);
      answer();
      await waitFor(() => expect(client.isMutating()).toBe(0));
      expect(writes(fetchMock).map(({ body }) => body.expected_draft.draft_id)).toEqual([9]);
    });

    it("shows the draft that replaced this one only once this one's write has settled", async () => {
      let replaced = false;
      let answer = () => {};
      const { parts, ...rest } = workspace({ ...DRAFT, draft_id: 17 });
      const next = { ...rest, parts: parts.map((p) => ({ ...p, draft_part_id: p.draft_part_id + 900 })) };
      const base = twoDrafts(
        () => replaced,
        next,
        core({
          write: () =>
            writes(fetchMock).length > 1
              ? json({ receipt: { ...receipt, draft_id: 17 }, workspace: next })
              : new Promise((done) => {
                  answer = () => done(json({ receipt, workspace: overridden(6) }));
                }),
        }),
      );
      const fetchMock: ReturnType<typeof core> = vi.fn((path: string, init?: RequestInit) => {
        if (init?.method || !path.endsWith("/drafts/17/header")) return base(path, init);
        const { draft, ...rest } = draftHeader(1);
        const header = { ...draft!.header, name: "Other kit" };
        return Promise.resolve(json({ ...rest, draft_id: 17, draft: { ...draft!, header } }));
      });
      const client = renderAt(fetchMock);
      await screen.findByText(DRAFT_OPEN);
      setQuantity("6");
      await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
      replaced = true;
      await reread(client);
      // React draws what a read changed a turn later.
      await act(() => new Promise((done) => setTimeout(done)));
      setQuantity("6");
      setName("Bracket kit v2 CD");
      answer();
      await waitFor(() => expect(field("Name").value).toBe("Other kit"));
      expect(field("Quantity of bracket.stl, blank for 2 from the Source").value).toBe("");
      await screen.findByText(/Not saved before the draft changed: Name: Bracket kit v2 CD\./);
      setQuantity("6");
      await waitFor(() => expect(writes(fetchMock)).toHaveLength(2));
      expect(writes(fetchMock).map(({ body }) => body.expected_draft.draft_id)).toEqual([9, 17]);
    });

    it("keeps it when another draft holds the same value", async () => {
      let replaced = false;
      const next = withGear(workspace({ ...DRAFT, draft_id: 17 }), {
        draft_part_id: 991,
        included: true,
      });
      const fetchMock = twoDrafts(
        () => replaced,
        next,
        core({
          write: (_path, init) =>
            decisionOf(init).kind === "set_included"
              ? problem(409, "draft_changed")
              : json({ receipt, workspace: overridden(5) }),
        }),
      );
      const client = renderAt(fetchMock);
      await screen.findByText(DRAFT_OPEN);
      fireEvent.click(gearIncluded());
      await screen.findByText(/^Not saved/);
      replaced = true;
      await reread(client);
      await waitFor(() => expect(gearIncluded().checked).toBe(true));
      // Draft 17 has the Include, so nothing asks for it there.
      setQuantity("7");
      await screen.findByText("Saved to the draft. The Build changes only when you accept.");
      replaced = false;
      await reread(client);
      await waitFor(() => expect(gearIncluded().checked).toBe(false));
      setQuantity("5");
      expect((await screen.findByText(/^Saved to the draft/)).textContent).toContain(
        "Still not saved: stl/gear.stl: Include",
      );
    });

    it("keeps a lost Exclude when only an answer from before it says excluded", async () => {
      let gear = false;
      let down = false;
      let lose = () => {};
      const base = core({
        draft: () => withGear(workspace(), { included: gear }),
        write: (_path, init) => {
          if (decisionOf(init).kind === "set_included") {
            // The Include commits, then the core goes away before it answers.
            gear = true;
            return new Promise((_done, reject) => {
              lose = () => {
                down = true;
                reject(new TypeError("Failed to fetch"));
              };
            });
          }
          return json({ receipt, workspace: withGear(overridden(5), { included: gear }) });
        },
      });
      const fetchMock = vi.fn((path: string, init?: RequestInit) =>
        down && path !== "/health"
          ? Promise.reject(new TypeError("Failed to fetch"))
          : base(path, init),
      );
      const client = renderAt(fetchMock);
      await screen.findByText(DRAFT_OPEN);
      fireEvent.click(gearIncluded());
      await waitFor(() => expect(gearIncluded().checked).toBe(true));
      fireEvent.click(gearIncluded());
      await waitFor(() => expect(client.isMutating()).toBe(2));
      lose();
      await waitFor(() => expect(client.isMutating()).toBe(0));
      down = false;
      await reread(client);
      await waitFor(() => expect(gearIncluded().checked).toBe(true));
      setQuantity("5");
      expect((await screen.findByText(/^Saved to the draft/)).textContent).toContain(
        "Still not saved: stl/gear.stl: Exclude",
      );
    });

    const setName = (value: string) => {
      fireEvent.change(field("Name"), { target: { value } });
      fireEvent.blur(field("Name"));
    };

    it.each([
      ["its own draft", false, [null, 9]],
      ["a draft another window opened", true, [null]],
    ])("holds an edit made while Start a draft runs for %s", async (_, other, sent) => {
      let open = false;
      let answer = () => {};
      const saved = (version: number) =>
        json({
          receipt: { profile_id: 2, draft_id: 9, header: draftHeader(version).draft },
          header: draftHeader(version),
        });
      const base = core({
        write: () =>
          writes(fetchMock).length > 1
            ? saved(2)
            : new Promise((done) => {
                answer = () =>
                  done(other ? problem(409, "draft_changed") : saved(1));
              }),
      });
      const fetchMock: ReturnType<typeof core> = vi.fn((path: string, init?: RequestInit) =>
        !open && !init?.method && path.endsWith("/drafts")
          ? Promise.resolve(json({ profile_id: 2, drafts: [] }))
          : base(path, init),
      );
      const client = renderAt(fetchMock);
      fireEvent.click(await screen.findByRole("button", { name: "Start a draft" }));
      await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
      setName("Typed meanwhile");
      open = true;
      if (other) await reread(client);
      answer();
      await waitFor(() => expect(client.isMutating()).toBe(0));
      expect(
        writes(fetchMock).map(({ body }) => body.expected_draft?.draft_id ?? null),
      ).toEqual(sent);
      if (other) {
        await screen.findByText(/Not saved before the draft changed: Name: Typed meanwhile/);
      } else {
        await screen.findByText("Saved to the draft. The Build changes only when you accept.");
      }
    });

    it.each([
      ["sends a name changed back", "Bracket kit", 3],
      ["sends nothing for a name typed and undone", "Changed kit", 2],
    ])("%s on the draft its first save started, while another save runs", async (_, name, sent) => {
      let version = 0;
      let header = draftHeader(null).build;
      let answer = () => {};
      const saved = () => ({
        ...draftHeader(version),
        draft: { ...draftHeader(version).draft!, header },
      });
      const base = core({
        write: (_path, init) => {
          version += 1;
          header = JSON.parse(String(init!.body)).header;
          const { draft, ...rest } = saved();
          const reply = json({
            receipt: { profile_id: 2, draft_id: 9, header: draft },
            header: { ...rest, draft },
          });
          return version === 2 ? new Promise((done) => (answer = () => done(reply))) : reply;
        },
      });
      const fetchMock: ReturnType<typeof core> = vi.fn((path: string, init?: RequestInit) => {
        if (init?.method) return base(path, init);
        if (path.endsWith("/drafts") && version === 0) {
          return Promise.resolve(json({ profile_id: 2, drafts: [] }));
        }
        return path.endsWith("/9/header") ? Promise.resolve(json(saved())) : base(path, init);
      });
      const client = renderAt(fetchMock);
      await screen.findByText(NO_DRAFT);
      setName("Changed kit");
      fireEvent.change(field("Customer"), { target: { value: "Acme" } });
      fireEvent.blur(field("Customer"));
      await waitFor(() => expect(writes(fetchMock)).toHaveLength(2));
      await screen.findByText(DRAFT_OPEN);
      fireEvent.change(field("Name"), { target: { value: "Typo" } });
      setName(name);
      answer();
      await waitFor(() => expect(client.isMutating()).toBe(0));
      expect(writes(fetchMock)).toHaveLength(sent);
      expect(header).toMatchObject({ name, customer: "Acme" });
      expect(field("Name").value).toBe(name);
    });

    describe("a correction after a save whose refresh did not answer", () => {
      /** Holds what is saved on draft 9. Its reads fail while `down` says so. */
      const start = async (open: boolean) => {
        const st = { version: open ? 1 : 0, header: draftHeader(1).draft!.header, down: false };
        let qty: number | null = null;
        const plan = () => ({ ...workspace(), parts: overridden(0).parts.map((p, i) => (i ? p : { ...p, quantity_override: qty })) });
        const head = () => ({
          ...draftHeader(1),
          draft: { ...draftHeader(1).draft!, header: st.header, header_version: st.version },
        });
        const base = core({
          draft: plan,
          write: (path, init) => {
            const body = JSON.parse(String(init!.body));
            if (st.version > 0 !== (body.expected_draft !== null)) return problem(409, "draft_changed");
            if (path.endsWith("/save")) {
              qty = body.decisions[0].value;
              return json({ receipt, workspace: plan() });
            }
            if (st.version > 0 && body.expected_header_version !== st.version) {
              return problem(409, "header_changed");
            }
            st.version += 1;
            st.header = body.header;
            return json({ receipt: { profile_id: 2, draft_id: 9, header: head().draft }, header: head() });
          },
        });
        const fetchMock: ReturnType<typeof core> = vi.fn((path: string, init?: RequestInit) => {
          if (init?.method || path === "/health") return base(path, init);
          if (st.down) return Promise.reject(new TypeError("Failed to fetch"));
          if (path.endsWith("/drafts") && st.version === 0) {
            return Promise.resolve(json({ profile_id: 2, drafts: [] }));
          }
          return path.endsWith("/9/header") ? Promise.resolve(json(head())) : base(path, init);
        });
        const client = renderAt(fetchMock);
        await screen.findByText(open ? DRAFT_OPEN : NO_DRAFT);
        return { st, client, fetchMock, settled: () => waitFor(() => expect(client.isMutating()).toBe(0)) };
      };

      it("is sent on the draft that was open", async () => {
        const { st, fetchMock, settled } = await start(true);
        const was = field("Name").value;
        st.down = true;
        setName("Temporary");
        await settled();
        expect(field("Name").value).toBe("Temporary");
        setName(was);
        await settled();
        expect(writes(fetchMock)).toHaveLength(2);
        expect(st.header.name).toBe(was);
      });

      it("is named as not saved when the save had started the draft", async () => {
        const { st, settled } = await start(false);
        const was = field("Name").value;
        st.down = true;
        setName("Temporary");
        await settled();
        setName(was);
        await settled();
        st.down = false;
        await screen.findByText(/^Not saved/);
        expect(field("Name").value).toBe(was);
      });
    });

    it.each([
      ["name", "Name: Bracket kit v2"],
      ["quantity", "stl/bracket.stl quantity: (from Source)"],
    ])("names a %s changed back on a draft that was replaced meanwhile", async (kind, named) => {
      const set = kind === "name" ? setName : setQuantity;
      let replaced = false;
      let reads = 0;
      let answer: (() => void) | undefined;
      const base = twoDrafts(
        () => replaced,
        { ...overridden(7), draft: { ...DRAFT, draft_id: 17 } },
        core({
          write: (path, init) => {
            const { header } = JSON.parse(String(init!.body));
            replaced = true;
            if (path.endsWith("/save")) return json({ receipt, workspace: overridden(6) });
            const draft = { ...draftHeader(2).draft!, header };
            return json({
              receipt: { profile_id: 2, draft_id: 9, header: draft },
              header: { ...draftHeader(2), draft },
            });
          },
        }),
      );
      const fetchMock: ReturnType<typeof core> = vi.fn((path: string, init?: RequestInit) => {
        // The first save's read finds draft 17. The one for the refused Include is held.
        if (replaced && path.endsWith("/drafts") && (reads += 1) === 2) {
          return new Promise((done) => (answer = () => done(base(path, init))));
        }
        if (path.endsWith("/drafts/17/header")) {
          const draft = { ...draftHeader(1).draft!, header: { ...BUILD, name: "Other kit" } };
          return Promise.resolve(json({ ...draftHeader(1), draft_id: 17, draft }));
        }
        return base(path, init);
      });
      renderAt(fetchMock);
      await screen.findByText(DRAFT_OPEN);
      const box = () =>
        field(kind === "name" ? "Name" : "Quantity of bracket.stl, blank for 2 from the Source");
      const was = box().value;
      set("6");
      fireEvent.click(gearIncluded());
      await waitFor(() => expect(answer).toBeDefined());
      expect(box().value).toBe("6");
      set(was);
      answer!();
      await waitFor(() => expect(box().value).toBe(kind === "name" ? "Other kit" : "7"));
      await waitFor(() =>
        expect(document.querySelector(".pp-save-status")!.textContent).toContain(named),
      );
      expect(writes(fetchMock)).toHaveLength(1);
    });

    it.each([
      ["a draft that another window accepted", true, 5],
      ["a draft started here that another window discarded", false, BASE.revision_id],
    ])("never builds on a late answer for %s", async (_, open, revision) => {
      let gone = false;
      let down = false;
      let answer = () => {};
      const base = core({
        open,
        write: (_path, init) => {
          if (writes(fetchMock).length > 1) return problem(409, "draft_changed");
          const draft = { ...draftHeader(2).draft!, header: JSON.parse(String(init!.body)).header };
          const reply = {
            receipt: { profile_id: 2, draft_id: 9, header: draft },
            header: { ...draftHeader(2), draft },
          };
          return new Promise((done) => (answer = () => done(json(reply))));
        },
      });
      const fetchMock: ReturnType<typeof core> = vi.fn((path: string, init?: RequestInit) => {
        if (init?.method || !gone || path === "/health") return base(path, init);
        if (down) return Promise.reject(new TypeError("Failed to fetch"));
        if (path.endsWith("/drafts")) return Promise.resolve(json({ profile_id: 2, drafts: [] }));
        const build = { ...BUILD, name: "Published", customer: "Theirs" };
        return Promise.resolve(json({ build, base: { ...BASE, revision_id: revision } }));
      });
      const client = renderAt(fetchMock);
      await screen.findByText(open ? DRAFT_OPEN : NO_DRAFT);
      setName("Before publish");
      await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
      gone = true;
      await reread(client);
      down = true;
      answer();
      await waitFor(() => expect(client.isMutating()).toBe(0));
      fireEvent.change(field("Order number"), { target: { value: "New order" } });
      fireEvent.blur(field("Order number"));
      await waitFor(() => expect(writes(fetchMock)).toHaveLength(2));
      expect(writes(fetchMock)[1]!.body).toMatchObject({
        expected_base: { revision_id: revision },
        header: { name: "Published", customer: "Theirs", order_number: "New order" },
      });
    });

    /** The first save's draft is accepted elsewhere (`gone`) and later reads fail (`down`). */
    const startedHere = () => {
      const st = { gone: false, down: false };
      let first: { answer: () => void; lose: () => void } | undefined;
      const base = core({
        open: false,
        write: (_path, init) => {
          const { header } = JSON.parse(String(init!.body));
          const draft = { ...draftHeader(1).draft!, header };
          const reply = {
            receipt: { profile_id: 2, draft_id: 9, header: draft },
            header: { ...draftHeader(1), draft },
          };
          return new Promise((done, refuse) => {
            first = {
              answer: () => done(json(reply)),
              lose: () => refuse(new TypeError("Failed to fetch")),
            };
          });
        },
      });
      const fetchMock: ReturnType<typeof core> = vi.fn((path: string, init?: RequestInit) => {
        if (init?.method || path === "/health") return base(path, init);
        if (st.down) return Promise.reject(new TypeError("Failed to fetch"));
        if (!st.gone || path.endsWith("/drafts")) return base(path, init);
        const build = { ...BUILD, name: "Different kit", customer: "Buyer B" };
        return Promise.resolve(json({ build, base: { plan_version: 5, revision_id: 5 } }));
      });
      return { st, fetchMock, first: () => first! };
    };

    it("never saves an edit queued with no draft open to a Plan accepted meanwhile", async () => {
      const { st, fetchMock, first } = startedHere();
      const client = renderAt(fetchMock);
      await screen.findByText(NO_DRAFT);
      setName("For Buyer A");
      await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
      fireEvent.change(field("Customer"), { target: { value: "Buyer A" } });
      fireEvent.blur(field("Customer"));
      st.gone = true;
      await reread(client);
      first().lose();
      await waitFor(() => expect(writes(fetchMock)).toHaveLength(2));
      st.down = true;
      first().answer();
      await screen.findByText(
        /^Not saved: The accepted Plan has changed since this edit\. Still not saved: Customer: Buyer A\./,
      );
      expect(writes(fetchMock)).toHaveLength(2);
      await waitFor(() => expect(field("Customer").value).toBe("Buyer B"));
    });

    it("says that a draft started here could not be loaded, until a read shows it", async () => {
      const { st, fetchMock, first } = startedHere();
      const client = renderAt(fetchMock);
      await screen.findByText(NO_DRAFT);
      setName("First edit");
      await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
      st.down = true;
      first().answer();
      await screen.findByText(DRAFT_UNREAD);
      expect(field("Name").value).toBe("First edit");
      expect(screen.queryByText(NO_DRAFT)).toBeNull();
      expect(screen.queryByRole("button", { name: "Start a draft" })).toBeNull();
      st.down = false;
      await reread(client);
      await screen.findByText(NO_DRAFT);
      expect(field("Name").value).toBe(BUILD.name);
      expect(screen.getByRole("button", { name: "Start a draft" })).toBeTruthy();
    });

    it("names an edit lost on the draft that Start opened as that draft's own", async () => {
      let open = false;
      let answer = () => {};
      const base = core({
        write: (path) => {
          if (path.endsWith("/save")) return json({ receipt, workspace: overridden(5) });
          if (writes(fetchMock).length > 1) return problem(400, "header_invalid");
          return new Promise((done) => {
            answer = () =>
              done(
                json({
                  receipt: { profile_id: 2, draft_id: 9, header: draftHeader(1).draft },
                  header: draftHeader(1),
                }),
              );
          });
        },
      });
      const fetchMock: ReturnType<typeof core> = vi.fn((path: string, init?: RequestInit) =>
        !open && !init?.method && path.endsWith("/drafts")
          ? Promise.resolve(json({ profile_id: 2, drafts: [] }))
          : base(path, init),
      );
      const client = renderAt(fetchMock);
      fireEvent.click(await screen.findByRole("button", { name: "Start a draft" }));
      await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
      setName("Typed meanwhile");
      open = true;
      answer();
      await waitFor(() => expect(client.isMutating()).toBe(0));
      await screen.findByText(DRAFT_OPEN);
      setQuantity("5");
      await screen.findByText(/^Saved to the draft.* Still not saved: Name: Typed meanwhile\./);
    });

    it("keeps a lost name when only a Part's save answers", async () => {
      let name = draftHeader(1).build.name;
      const was = name;
      let down = false;
      let lose = () => {};
      const base = core({
        write: (path) =>
          path.endsWith("/save")
            ? json({ receipt, workspace: overridden(5) })
            : new Promise((_done, reject) => {
                // It commits, then the core goes away before it answers.
                name = "Second name";
                lose = () => {
                  down = true;
                  reject(new TypeError("Failed to fetch"));
                };
              }),
      });
      const fetchMock = vi.fn((path: string, init?: RequestInit) => {
        if (down && path !== "/health") return Promise.reject(new TypeError("Failed to fetch"));
        if (!init?.method && path.endsWith("/drafts/9/header")) {
          const { draft, ...rest } = draftHeader(1);
          return Promise.resolve(
            json({ ...rest, draft: { ...draft!, header: { ...draft!.header, name } } }),
          );
        }
        return base(path, init);
      });
      const client = renderAt(fetchMock);
      await screen.findByText(DRAFT_OPEN);
      setName("Second name");
      await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
      setName(was);
      await waitFor(() => expect(client.isMutating()).toBe(2));
      lose();
      await waitFor(() => expect(client.isMutating()).toBe(0));
      down = false;
      setQuantity("5");
      expect((await screen.findByText(/^Saved to the draft/)).textContent).toContain(
        `Still not saved: Name: ${was}`,
      );
    });

    it.each([
      ["the name", "typed again"],
      ["the name", "entered"],
      ["a quantity", "typed again"],
      ["a quantity", "entered"],
    ])(
      "never sends %s left by a lost save over another window's, until it is %s",
      async (kind, how) => {
        const named = kind === "the name";
        let down = false;
        let other = false;
        let lose = () => {};
        const theirs = () => {
          const { draft, ...rest } = draftHeader(5);
          return { ...rest, draft: { ...draft!, header: { ...draft!.header, name: "Theirs" } } };
        };
        const base = core({
          draft: () => (other ? overridden(8) : workspace()),
          write: () =>
            other
              ? problem(400, "refused")
              : new Promise((_done, reject) => {
                  lose = () => {
                    down = true;
                    reject(new TypeError("Failed to fetch"));
                  };
                }),
        });
        const fetchMock = vi.fn((path: string, init?: RequestInit) => {
          if (down && path !== "/health") return Promise.reject(new TypeError("Failed to fetch"));
          if (other && !init?.method && path.endsWith("/drafts/9/header")) {
            return Promise.resolve(json(theirs()));
          }
          return base(path, init);
        });
        const client = renderAt(fetchMock);
        await screen.findByText(DRAFT_OPEN);
        const box = named
          ? field("Name")
          : field("Quantity of bracket.stl, blank for 2 from the Source");
        const was = box.value;
        const set = named ? setName : setQuantity;
        set(named ? "Second name" : "6");
        await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
        set(was);
        await waitFor(() => expect(client.isMutating()).toBe(2));
        lose();
        await waitFor(() => expect(client.isMutating()).toBe(0));
        const sent = writes(fetchMock).length;
        // The user only passes through a field. The last read predates both saves.
        const pass = async () => {
          const left = named ? field("Customer") : box;
          fireEvent.focus(left);
          fireEvent.blur(left);
          await act(() => new Promise((done) => setTimeout(done, 20)));
          expect(writes(fetchMock)).toHaveLength(sent);
          expect(box.value).toBe(was);
        };
        await pass();
        down = false;
        other = true;
        await reread(client);
        await pass();
        if (how === "entered") {
          fireEvent.keyDown(box, { key: "Enter" });
        } else {
          fireEvent.change(box, { target: { value: "7" } });
          set(was);
        }
        await waitFor(() => expect(writes(fetchMock)).toHaveLength(sent + 1));
        const { body } = writes(fetchMock).at(-1)!;
        expect(named ? body.header.name : (body.decisions[0].value ?? "")).toBe(was);
      },
    );

    describe.each(["name", "quantity"])("a %s changed back while its first save is lost", (kind) => {
      const named = kind === "name";
      const first = named ? "Second name" : "6";
      /** The core holds what is saved here, and can go away before it answers. */
      const start = async (earlier = false) => {
        // `earlier` starts on draft 17, where an edit of the same field is refused.
        const core9 = { name: "", quantity: null as number | null, down: false, earlier };
        const header = () => {
          const { draft, ...rest } = draftHeader(1);
          const name = core9.name || draft!.header.name;
          return { ...rest, draft: { ...draft!, header: { ...draft!.header, name } } };
        };
        const plan = () => {
          const [bracket, gear] = workspace().parts;
          return {
            ...workspace(),
            parts: [{ ...bracket!, quantity_override: core9.quantity }, gear!],
          };
        };
        let lose = () => {};
        const base = core({
          draft: plan,
          write: (path, init) => {
            if (core9.earlier) return problem(409, "draft_changed");
            const { header: sent, decisions } = JSON.parse(String(init!.body));
            if (decisions?.[0].kind === "set_included") return json({ receipt, workspace: plan() });
            if (path.endsWith("/save")) core9.quantity = decisions[0].value;
            else core9.name = sent.name;
            return new Promise((_done, reject) => {
              lose = () => {
                core9.down = true;
                reject(new TypeError("Failed to fetch"));
              };
            });
          },
        });
        const fetchMock = vi.fn((path: string, init?: RequestInit) => {
          if (core9.down && path !== "/health") {
            return Promise.reject(new TypeError("Failed to fetch"));
          }
          if (!init?.method && path.endsWith("/drafts/9/header")) {
            return Promise.resolve(json(header()));
          }
          const next = workspace({ ...DRAFT, draft_id: 17 });
          return twoDrafts(() => core9.earlier, next, base)(path, init);
        });
        const client = renderAt(fetchMock);
        await screen.findByText(DRAFT_OPEN);
        const box = named
          ? field("Name")
          : field("Quantity of bracket.stl, blank for 2 from the Source");
        const was = box.value;
        const settle = () => waitFor(() => expect(client.isMutating()).toBe(0));
        if (earlier) {
          (named ? setName : setQuantity)("3");
          await screen.findByText(/^Not saved/);
          await settle();
          core9.earlier = false;
          await reread(client);
          await screen.findByText(/Not saved before the draft changed/);
        }
        const sent = writes(fetchMock).length;
        (named ? setName : setQuantity)(first);
        await waitFor(() => expect(writes(fetchMock)).toHaveLength(sent + 1));
        const saveAnother = async () => {
          fireEvent.click(gearIncluded());
          await settle();
          await waitFor(() => expect(client.isFetching()).toBe(0));
        };
        return { core9, client, fetchMock, box, was, lose: () => lose(), settle, saveAnother };
      };

      it("is sent when it was typed before the failure and left after it", async () => {
        const { core9, fetchMock, box, was, lose, settle } = await start();
        fireEvent.change(box, { target: { value: was } });
        lose();
        await settle();
        const sent = writes(fetchMock).length;
        core9.down = false;
        fireEvent.blur(box);
        await waitFor(() => expect(writes(fetchMock).length).toBeGreaterThan(sent));
        const { body } = writes(fetchMock).at(-1)!;
        expect(named ? body.header.name : (body.decisions[0].value ?? "")).toBe(was);
      });

      it.each([
        ["", false],
        [", after an earlier draft lost it too", true],
      ])("follows the Plan again once a read shows it saved%s", async (_, earlier) => {
        const { core9, client, box, was, lose, settle, saveAnother } = await start(earlier);
        (named ? setName : setQuantity)(was);
        lose();
        await settle();
        fireEvent.focus(box);
        fireEvent.blur(box);
        // The core had taken the second save too.
        Object.assign(core9, { name: "", quantity: null, down: false });
        await saveAnother();
        expect(box.value).toBe(was);
        Object.assign(core9, { name: "Theirs", quantity: 8 });
        await reread(client);
        await waitFor(() => expect(box.value).toBe(named ? "Theirs" : "8"));
      });
    });

    it.each(["name", "quantity"])(
      "still names a refused %s that was typed again before the refusal's read answered",
      async (kind) => {
        const named = kind === "name";
        let reads: (() => void)[] | null = null;
        const base = core({
          write: (path, init) => {
            if (path.endsWith("/save") && decisionOf(init).kind === "set_included") {
              return json({ receipt, workspace: withGear(workspace(), { included: true }) });
            }
            reads = [];
            return problem(409, named ? "header_changed" : "draft_changed");
          },
        });
        const fetchMock = vi.fn((path: string, init?: RequestInit) => {
          if (!reads || init?.method || !path.includes("/drafts")) return base(path, init);
          return new Promise<Response>((done) => reads!.push(() => void base(path).then(done)));
        });
        const client = renderAt(fetchMock);
        await screen.findByText(DRAFT_OPEN);
        const box = named
          ? field("Name")
          : field("Quantity of bracket.stl, blank for 2 from the Source");
        const set = named ? setName : setQuantity;
        set("6");
        await waitFor(() => expect(reads?.length).toBeGreaterThan(0));
        fireEvent.change(box, { target: { value: "7" } });
        set("6");
        const late = reads!;
        reads = null;
        late.forEach((answer) => answer());
        await waitFor(() => expect(client.isMutating()).toBe(0));
        fireEvent.click(gearIncluded());
        expect((await screen.findByText(/^Saved to the draft/)).textContent).toContain(
          `Still not saved: ${named ? "Name" : "stl/bracket.stl quantity"}: 6`,
        );
        expect(box.value).toBe("6");
      },
    );

    it("keeps a lost Exclude when a read from before it answers late", async () => {
      let gear = false;
      let hold = false;
      let late = () => {};
      let fail = () => {};
      const base = core({
        draft: () => withGear(workspace(), { included: gear }),
        write: (_path, init) => {
          const { kind, value } = decisionOf(init);
          if (kind !== "set_included") {
            return json({ receipt, workspace: withGear(overridden(5), { included: gear }) });
          }
          if (!value) return problem(409, "draft_changed");
          return new Promise((done) => {
            fail = () => {
              gear = true;
              done(json({ receipt, workspace: withGear(workspace(), { included: true }) }));
            };
          });
        },
      });
      const fetchMock = vi.fn((path: string, init?: RequestInit) => {
        if (hold && !init?.method && path.endsWith("/drafts/9")) {
          hold = false;
          const old = json(withGear(workspace(), { included: false }));
          return new Promise<Response>((done) => (late = () => done(old)));
        }
        if (path.startsWith("/api/v2/plans/2/history")) {
          return Promise.resolve(json({ plan_id: 2, entries: [], next_cursor: null }));
        }
        return base(path, init);
      });
      const client = renderAt(fetchMock);
      await screen.findByText(DRAFT_OPEN);
      fireEvent.click(gearIncluded());
      await waitFor(() => expect(gearIncluded().checked).toBe(true));
      fireEvent.click(gearIncluded());
      await waitFor(() => expect(client.isMutating()).toBe(2));
      hold = true;
      void client.refetchQueries({ queryKey: ["core", "plan", 2] });
      await waitFor(() => expect(hold).toBe(false));
      // Off the Plan tab, a settled save does not start a read of its own.
      fireEvent.click(screen.getByRole("link", { name: "History" }));
      fail();
      await waitFor(() => expect(client.isMutating()).toBe(0));
      await act(async () => late());
      await waitFor(() => expect(client.isFetching({ queryKey: ["core", "plan", 2] })).toBe(0));
      fireEvent.click(screen.getByRole("link", { name: /^Plan/ }));
      await waitFor(() => expect(gearIncluded().checked).toBe(true));
      setQuantity("5");
      expect((await screen.findByText(/^Saved to the draft/)).textContent).toContain(
        "Still not saved: stl/gear.stl: Exclude",
      );
    });

    it("names it again on its own draft after the same edit saved on another", async () => {
      let replaced = false;
      let gear = false;
      const next = () =>
        withGear(workspace({ ...DRAFT, draft_id: 17 }), { draft_part_id: 991, included: gear });
      const base = core({
        write: (_path, init) => {
          if (decisionOf(init).kind !== "set_included") {
            return json({ receipt, workspace: overridden(5) });
          }
          if (!replaced) return problem(409, "draft_changed");
          gear = true;
          return json({ receipt: { ...receipt, draft_id: 17 }, workspace: next() });
        },
      });
      const fetchMock = vi.fn((path: string, init?: RequestInit) =>
        twoDrafts(() => replaced, next(), base)(path, init),
      );
      const client = renderAt(fetchMock);
      await screen.findByText(DRAFT_OPEN);
      fireEvent.click(gearIncluded());
      await screen.findByText(/^Not saved/);
      replaced = true;
      await reread(client);
      await waitFor(() => expect(gearIncluded().checked).toBe(false));
      fireEvent.click(gearIncluded());
      await screen.findByText("Saved to the draft. The Build changes only when you accept.");
      expect(writes(fetchMock).at(-1)!.body.expected_draft.draft_id).toBe(17);
      replaced = false;
      await reread(client);
      await waitFor(() => expect(gearIncluded().checked).toBe(false));
      setQuantity("5");
      await screen.findByText(/^Saved to the draft.*Still not saved: stl\/gear\.stl: Include/);
    });
  });

  it("sends an edit queued behind a read that paused while the window was hidden", async () => {
    let up = true;
    let saves = 0;
    let first = () => {};
    const receipt = {
      profile_id: 2,
      draft_id: 9,
      reconciliation_id: 1,
      snapshot_digest: DIGEST,
      saved_at: "2026-11-07T00:00:00.000Z",
    };
    const base = core({
      write: (path) => {
        if (path !== "/api/v2/plans/2/drafts/save") return undefined;
        saves += 1;
        const saved = () => json({ receipt, workspace: workspace() });
        return saves > 1 ? saved() : new Promise((done) => (first = () => done(saved())));
      },
    });
    const fetchMock = vi.fn((path: string, init?: RequestInit) =>
      up || path === "/health" ? base(path, init) : Promise.reject(new TypeError("Failed to fetch")),
    );
    const client = renderAt(fetchMock);
    const quantity = await screen.findByRole("textbox", { name: /Quantity of bracket\.stl/ });
    fireEvent.click(screen.getByRole("checkbox", { name: "Include gear.stl" }));
    fireEvent.change(quantity, { target: { value: "7" } });
    fireEvent.blur(quantity);
    await waitFor(() => expect(saves).toBe(1));
    try {
      act(() => {
        focusManager.setFocused(false);
        onlineManager.setOnline(false);
      });
      up = false;
      first();
      await waitFor(() =>
        expect(client.getQueryState(["core", "plan", 2])?.fetchStatus).toBe("paused"),
      );
      expect(saves).toBe(1);
      up = true;
      act(() => focusManager.setFocused(true));
      await waitFor(() => expect(saves).toBe(2));
      await screen.findByText("Saved to the draft. The Build changes only when you accept.");
    } finally {
      act(() => {
        focusManager.setFocused(undefined);
        onlineManager.setOnline(true);
      });
    }
  });

  it.each(["header", "Part"])(
    "never saves a queued %s edit to a draft that replaced its own",
    async (kind) => {
      const next = { ...DRAFT, draft_id: 17 };
      let replaced = false;
      let first = () => {};
      const base = core({
        write: (path) =>
          path === "/api/v2/plans/2/drafts/save"
            ? new Promise((_, refuse) => (first = () => refuse(new TypeError("Failed to fetch"))))
            : undefined,
      });
      const fetchMock = vi.fn((path: string, init?: RequestInit) => {
        if (replaced && !init?.method) {
          if (path.endsWith("/drafts")) {
            return Promise.resolve(json({ profile_id: 2, drafts: [next] }));
          }
          if (path.endsWith("/drafts/17")) return Promise.resolve(json(workspace(next)));
          if (path.endsWith("/drafts/17/header")) {
            return Promise.resolve(json({ ...draftHeader(1), draft_id: 17 }));
          }
        }
        return base(path, init);
      });
      const client = renderAt(fetchMock);
      fireEvent.click(await screen.findByRole("checkbox", { name: "Include gear.stl" }));
      const edited =
        kind === "header"
          ? field("Name")
          : field("Quantity of bracket.stl, blank for 2 from the Source");
      fireEvent.change(edited, { target: { value: kind === "header" ? "Kit v9" : "5" } });
      fireEvent.blur(edited);
      await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
      replaced = true;
      await act(() => client.refetchQueries({ queryKey: ["core", "plan", 2] }));
      for (let sent = 1; sent <= 3; sent += 1) {
        await waitFor(() => expect(writes(fetchMock)).toHaveLength(sent));
        first();
      }
      await screen.findByText(
        `Not saved: Another draft is open now. Not saved before the draft changed: stl/gear.stl: Include; ${kind === "header" ? "Name: Kit v9" : "stl/bracket.stl quantity: 5"}. Make the change here if you still want it.`,
      );
      // The next edit does not take the refused one along: its field shows the new draft.
      expect(edited.value).toBe(kind === "header" ? "Bracket kit v2" : "");
      fireEvent.focus(field("Customer"));
      fireEvent.blur(field("Customer"));
      fireEvent.focus(edited);
      fireEvent.blur(edited);
      const bodies = writes(fetchMock).map((sent) => sent.body);
      expect(bodies).toEqual(Array(3).fill(bodies[0]));
      expect(bodies[0].expected_draft.draft_id).toBe(9);
    },
  );

  it("names each edit a dropped network lost, until that edit is saved", async () => {
    let up = false;
    const fetchMock = core({
      write: (path, init) => {
        if (path !== "/api/v2/plans/2/drafts/save") return undefined;
        const kind = JSON.parse(String(init!.body)).decisions[0].kind;
        if (!up && kind === "set_included") return Promise.reject(new TypeError("Failed to fetch"));
        return json({
          receipt: {
            profile_id: 2,
            draft_id: 9,
            reconciliation_id: 1,
            snapshot_digest: DIGEST,
            saved_at: "2026-11-07T00:00:00.000Z",
          },
          workspace: workspace(),
        });
      },
    });
    renderAt(fetchMock);
    const include = await screen.findByRole("checkbox", { name: "Include gear.stl" });
    const quantity = field("Quantity of bracket.stl, blank for 2 from the Source");
    act(() => onlineManager.setOnline(false));
    try {
      fireEvent.click(include);
      fireEvent.change(quantity, { target: { value: "5" } });
      fireEvent.blur(quantity);
      const status = await screen.findByText(/^Saved to the draft\./);
      expect(status.textContent).toBe(
        "Saved to the draft. The Build changes only when you accept. Still not saved: stl/gear.stl: Include. Make the change again.",
      );
      expect(status.hasAttribute("data-failed")).toBe(true);
    } finally {
      act(() => onlineManager.setOnline(true));
    }
    up = true;
    fireEvent.click(include);
    await screen.findByText("Saved to the draft. The Build changes only when you accept.");
    expect(writes(fetchMock).map((w) => w.body.decisions[0].kind)).toEqual([
      ...Array(3).fill("set_included"),
      "set_quantity_override",
      "set_included",
    ]);
  });

  it("sends a quantity once when Enter is followed by a blur while it saves", async () => {
    const held: (() => void)[] = [];
    const receipt = {
      profile_id: 2,
      draft_id: 9,
      reconciliation_id: 1,
      snapshot_digest: DIGEST,
      saved_at: "2026-11-07T00:00:00.000Z",
    };
    const fetchMock = core({
      write: (path) =>
        path === "/api/v2/plans/2/drafts/save"
          ? new Promise<Response>((resolve) => {
              held.push(() => resolve(json({ receipt, workspace: overridden(5) })));
            })
          : undefined,
    });
    renderAt(fetchMock);
    const quantity = await screen.findByRole<HTMLInputElement>("textbox", {
      name: /Quantity of bracket\.stl/,
    });
    fireEvent.change(quantity, { target: { value: "5" } });
    fireEvent.keyDown(quantity, { key: "Enter" });
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
    fireEvent.blur(quantity);
    act(() => held.splice(0).forEach((release) => release()));
    await screen.findByText("Saved to the draft. The Build changes only when you accept.");
    act(() => held.splice(0).forEach((release) => release()));
    expect(writes(fetchMock)).toHaveLength(1);
    expect(quantity.isConnected).toBe(true);
  });

  it("keeps focus and later typing in a quantity when its save lands", async () => {
    const held: (() => void)[] = [];
    const receipt = {
      profile_id: 2,
      draft_id: 9,
      reconciliation_id: 1,
      snapshot_digest: DIGEST,
      saved_at: "2026-11-07T00:00:00.000Z",
    };
    let current = workspace();
    const fetchMock = core({
      draft: () => current,
      write: (path) =>
        path === "/api/v2/plans/2/drafts/save"
          ? new Promise<Response>((resolve) => {
              held.push(() => {
                current = overridden(5);
                resolve(json({ receipt, workspace: current }));
              });
            })
          : undefined,
    });
    renderAt(fetchMock);
    const quantity = await screen.findByRole<HTMLInputElement>("textbox", {
      name: /Quantity of bracket\.stl/,
    });
    quantity.focus();
    fireEvent.change(quantity, { target: { value: "5" } });
    fireEvent.keyDown(quantity, { key: "Enter" });
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
    fireEvent.change(quantity, { target: { value: "6" } });
    act(() => held.splice(0).forEach((release) => release()));
    await screen.findByText("Saved to the draft. The Build changes only when you accept.");
    expect(quantity.isConnected).toBe(true);
    expect(document.activeElement).toBe(quantity);
    expect(quantity.value).toBe("6");
  });

  it("refuses a blank name without sending", async () => {
    const fetchMock = core();
    renderAt(fetchMock);
    const name = await screen.findByRole<HTMLInputElement>("textbox", { name: "Name" });
    fireEvent.change(name, { target: { value: "   " } });
    fireEvent.blur(name);
    expect(await screen.findByText("A Build needs a name.")).toBeTruthy();
    expect(name.getAttribute("aria-invalid")).toBe("true");
    expect(writes(fetchMock)).toHaveLength(0);
  });

  it("says an open draft saves as it changes and Accept snapshots the accepted Plan first", async () => {
    renderAt(core());
    expect(await screen.findByText(DRAFT_OPEN)).toBeTruthy();
    expect(DRAFT_OPEN).toMatch(/Changes save to it as you make them/);
    expect(DRAFT_OPEN).toMatch(/the Build changes only when you accept/);
    expect(DRAFT_OPEN).toMatch(/Accept first saves a snapshot of the accepted Plan when it can/);
  });

  it("shows the accepted header with no draft, and Start a draft saves it unchanged", async () => {
    const fetchMock = core({ open: false });
    renderAt(fetchMock);
    expect(await screen.findByText(NO_DRAFT)).toBeTruthy();
    expect(field("Name").value).toBe("Bracket kit");
    expect(screen.queryByRole("table", { name: /Parts/ })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Start a draft" }));
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
    expect(writes(fetchMock)[0]!.body).toEqual({
      expected_base: BASE,
      expected_draft: null,
      expected_header_version: null,
      header: BUILD,
    });
  });

  it("autosaves Part choices as one decision each, against the draft it read", async () => {
    const saved = workspace({ ...DRAFT, lifecycle_version: 3 });
    let current = workspace();
    const fetchMock = core({
      draft: () => current,
      write: (path) => {
        if (path !== "/api/v2/plans/2/drafts/save") return undefined;
        current = saved;
        return json({
          receipt: {
            profile_id: 2,
            draft_id: 9,
            reconciliation_id: 1,
            snapshot_digest: DIGEST,
            saved_at: "2026-11-07T00:00:00.000Z",
          },
          workspace: saved,
        });
      },
    });
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("checkbox", { name: "Include gear.stl" }));
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
    const quantity = screen.getByRole<HTMLInputElement>("textbox", {
      name: /Quantity of bracket\.stl/,
    });
    fireEvent.change(quantity, { target: { value: "0" } });
    fireEvent.blur(quantity);
    expect(await screen.findByText(/A whole number from 1 to 10,000/)).toBeTruthy();
    expect(writes(fetchMock)).toHaveLength(1);
    fireEvent.change(quantity, { target: { value: "5" } });
    fireEvent.keyDown(quantity, { key: "Enter" });
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(2));
    const [include, count] = writes(fetchMock);
    const target = (file: string) => ({
      part_key: file,
      relative_path: `stl/${file}`,
      source_layer: "base:Kit",
    });
    expect(include!.body).toEqual({
      decisions: [{ kind: "set_included", target: target("gear.stl"), value: true }],
      expected_base: BASE,
      expected_draft: DRAFT,
      remap_checkoff_links: false,
    });
    expect(count!.body.decisions).toEqual([
      { kind: "set_quantity_override", target: target("bracket.stl"), value: 5 },
    ]);
    expect(count!.body.expected_draft.lifecycle_version).toBe(3);
    expect(include!.key).not.toBe(count!.key);
  });

  it("hides the order fields when the Orders module is off and says why", async () => {
    renderAt(core({ orders: "off" }));
    await screen.findByRole("textbox", { name: "Name" });
    await waitFor(() => expect(screen.queryByRole("textbox", { name: "Customer" })).toBeNull());
    expect(screen.getByText("The Orders module is off.")).toBeTruthy();
  });
});

describe("UI6-02 Accept gate", () => {
  it("shows old and new values, printed units, plates, stock and duplicate orders, and the snapshot", async () => {
    renderAt(core());
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    await within(gate).findByText(/saves a snapshot of the accepted Plan before it accepts/);
    const header = within(gate).getByRole("row", { name: /Name/ });
    expect(header.textContent).toContain("Bracket kit");
    expect(header.textContent).toContain("Bracket kit v2");
    expect(within(gate).getByText("gear.stl: Quantity none to 4")).toBeTruthy();
    expect(within(gate).getByText("gear.stl, unit 1: printed")).toBeTruthy();
    expect(within(gate).getByText("Plate 1 on Voron 2.4 is cleared (3 units)")).toBeTruthy();
    expect(
      within(gate).getByText(
        "The Plan's units change, so Accept clears these Plates. Laying Plates out again is not available in this UI yet.",
      ),
    ).toBeTruthy();
    expect(within(gate).getByText(/Spoolman is off/)).toBeTruthy();
    expect(within(gate).getByText("Order PO-7 is also on Other kit")).toBeTruthy();
  });

  it("says no plates change when Accept keeps the layout (GRE-1530, GRE-1550)", async () => {
    const kept = preview(1);
    if (kept.kind === "changed") kept.changes.plates.cleared = [];
    renderAt(core({ preview: () => json(kept) }));
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    await within(gate).findByText(/saves a snapshot/);
    expect(within(gate).getByText("No plates change.")).toBeTruthy();
    expect(within(gate).queryByText(PLATES_CLEARED)).toBeNull();
  });

  it("keeps Accept off with the reason while work blocks it", async () => {
    const fetchMock = core({ preview: () => json(preview(1, true)) });
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    await within(gate).findByText(/Accept waits for running work to finish: print job/);
    const accept = within(gate).getByRole("button", { name: "Accept" });
    expect(accept.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(accept);
    expect(writes(fetchMock)).toHaveLength(0);
  });
  it("keeps Accept off while checkoff links or queued sends point at the Plan", async () => {
    const held = preview(1);
    if (held.kind === "changed") {
      held.changes.production = {
        checkoff_link_count: 2,
        send_queue_item_count: 1,
        unmappable: [],
      };
    }
    const fetchMock = core({ preview: () => json(held) });
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    await within(gate).findByText(/2 checkoff links and 1 queued send point at this Plan/);
    const accept = within(gate).getByRole("button", { name: "Accept" });
    expect(accept.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(accept);
    expect(writes(fetchMock)).toHaveLength(0);
  });
});

describe("UI6-03 and UI6-04 Accept sends the previewed revision", () => {
  it("accepts exactly the previewed revision with a key, then shows the new version", async () => {
    const fetchMock = core({
      write: (path) => (path === "/api/v2/plans/2/drafts/9/apply" ? json(RECEIPT) : undefined),
    });
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    await within(gate).findByText(/saves a snapshot/);
    fireEvent.click(within(gate).getByRole("button", { name: "Accept" }));
    expect(await screen.findByText(/Accepted\. The Plan is now version/)).toBeTruthy();
    const [sent] = writes(fetchMock);
    expect(sent).toMatchObject({ path: "/api/v2/plans/2/drafts/9/apply", method: "POST" });
    expect(sent!.key).toMatch(/\S/);
    expect(sent!.body).toEqual({
      expected_snapshot_digest: DIGEST,
      expected_lifecycle_version: 2,
      expected_base: BASE,
      expected_header_version: 1,
      remap_checkoff_links: false,
    });
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("drops the draft save status once the draft is accepted", async () => {
    const fetchMock = core({
      write: (path) => {
        if (path === "/api/v2/plans/2/drafts/9/apply") return json(RECEIPT);
        if (path !== "/api/v2/plans/2/drafts/save") return undefined;
        return json({
          receipt: {
            profile_id: 2,
            draft_id: 9,
            reconciliation_id: 1,
            snapshot_digest: DIGEST,
            saved_at: "2026-11-07T00:00:00.000Z",
          },
          workspace: workspace(),
        });
      },
    });
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("checkbox", { name: "Include gear.stl" }));
    await screen.findByText("Saved to the draft. The Build changes only when you accept.");
    fireEvent.click(screen.getByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    await within(gate).findByText(/saves a snapshot/);
    fireEvent.click(within(gate).getByRole("button", { name: "Accept" }));
    expect(await screen.findByText(/Accepted\. The Plan is now version/)).toBeTruthy();
    expect(screen.queryByText(/Saved to the draft/)).toBeNull();
  });

  it("keeps Accept off while it previews again after a refusal", async () => {
    let previews = 0;
    let release = () => {};
    const fetchMock = core({
      preview: () => {
        previews += 1;
        if (previews === 1) return json(preview(1));
        return new Promise<Response>((resolve) => {
          release = () => resolve(json(preview(2)));
        });
      },
      write: (path) =>
        path === "/api/v2/plans/2/drafts/9/apply" ? problem(409, "draft_changed") : undefined,
    });
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    await within(gate).findByText(/saves a snapshot/);
    fireEvent.click(within(gate).getByRole("button", { name: "Accept" }));
    await within(gate).findByText(/The draft changed after this preview/);
    await waitFor(() => expect(previews).toBe(2));
    const accept = within(gate).getByRole("button", { name: "Accept" });
    await waitFor(() => expect(accept.getAttribute("aria-disabled")).toBe("true"));
    fireEvent.click(accept);
    expect(writes(fetchMock).filter((w) => w.path.endsWith("/apply"))).toHaveLength(1);
    act(() => release());
    await waitFor(() => expect(accept.getAttribute("aria-disabled")).toBeNull());
  });

  it("keeps Accept off and hides the old changes when the preview after a refusal fails", async () => {
    let previews = 0;
    const fetchMock = core({
      preview: () => (++previews === 1 ? json(preview(1)) : problem(409, "base_changed")),
      write: (path) =>
        path === "/api/v2/plans/2/drafts/9/apply" ? problem(409, "draft_changed") : undefined,
    });
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    await within(gate).findByText(/saves a snapshot/);
    fireEvent.click(within(gate).getByRole("button", { name: "Accept" }));
    await within(gate).findByRole("button", { name: "Check again" });
    expect(previews).toBe(2);
    expect(within(gate).queryByText(/saves a snapshot/)).toBeNull();
    const accept = within(gate).getByRole("button", { name: "Accept" });
    expect(accept.getAttribute("aria-disabled")).toBe("true");
    expect(
      within(gate).getByText("The preview failed. Check again before you accept."),
    ).toBeTruthy();
    fireEvent.click(accept);
    expect(writes(fetchMock).filter((w) => w.path.endsWith("/apply"))).toHaveLength(1);
  });

  it("refuses a stale Accept, previews again and sends the next Accept with a new key", async () => {
    let accepts = 0;
    let previews = 0;
    const fetchMock = core({
      preview: () => json(preview(++previews)),
      write: (path) => {
        if (path !== "/api/v2/plans/2/drafts/9/apply") return undefined;
        accepts += 1;
        return accepts === 1 ? problem(409, "draft_changed") : json(RECEIPT);
      },
    });
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    await within(gate).findByText(/saves a snapshot/);
    fireEvent.click(within(gate).getByRole("button", { name: "Accept" }));
    expect(await within(gate).findByText(/The draft changed after this preview/)).toBeTruthy();
    await waitFor(() => expect(previews).toBe(2));
    await waitFor(() =>
      expect(
        within(gate).getByRole("button", { name: "Accept" }).getAttribute("aria-disabled"),
      ).toBeNull(),
    );
    fireEvent.click(within(gate).getByRole("button", { name: "Accept" }));
    await screen.findByText(/Accepted\. The Plan is now version/);
    const [stale, fresh] = writes(fetchMock);
    expect(stale!.body.expected_header_version).toBe(1);
    expect(fresh!.body.expected_header_version).toBe(2);
    expect(fresh!.key).not.toBe(stale!.key);
  });

  it("resends an Accept whose outcome is unknown with the same key, without a new preview", async () => {
    let accepts = 0;
    let previews = 0;
    const fetchMock = core({
      preview: () => json(preview(++previews)),
      write: (path) => {
        if (path !== "/api/v2/plans/2/drafts/9/apply") return undefined;
        accepts += 1;
        return accepts === 1 ? problem(503, "outcome_unknown") : json(RECEIPT);
      },
    });
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    await within(gate).findByText(/saves a snapshot/);
    fireEvent.click(within(gate).getByRole("button", { name: "Accept" }));
    await screen.findByText(/Accepted\. The Plan is now version/);
    const [first, replay] = writes(fetchMock);
    expect(replay!.key).toBe(first!.key);
    expect(previews).toBe(1);
  });

  it("keeps the Accept key after unknown outcomes, so the next Accept replays it", async () => {
    let accepts = 0;
    let previews = 0;
    const fetchMock = core({
      preview: () => json(preview(++previews)),
      write: (path) => {
        if (path !== "/api/v2/plans/2/drafts/9/apply") return undefined;
        accepts += 1;
        return accepts <= 3 ? problem(503, "outcome_unknown") : json(RECEIPT);
      },
    });
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    await within(gate).findByText(/saves a snapshot/);
    fireEvent.click(within(gate).getByRole("button", { name: "Accept" }));
    await waitFor(() => expect(accepts).toBe(3));
    expect(
      await within(gate).findByText(/could not confirm whether Accept went through/),
    ).toBeTruthy();
    await waitFor(() =>
      expect(
        within(gate).getByRole("button", { name: "Accept" }).getAttribute("aria-disabled"),
      ).toBeNull(),
    );
    fireEvent.click(within(gate).getByRole("button", { name: "Accept" }));
    await screen.findByText(/Accepted\. The Plan is now version/);
    expect(new Set(writes(fetchMock).map((sent) => sent.key)).size).toBe(1);
    expect(previews).toBe(1);
  });

  it("resends a draft save whose outcome is unknown with the same key", async () => {
    let saves = 0;
    const fetchMock = core({
      write: (path) => {
        if (path !== "/api/v2/plans/2/drafts/save") return undefined;
        saves += 1;
        return saves === 1
          ? problem(503, "outcome_unknown")
          : json({
              receipt: {
                profile_id: 2,
                draft_id: 9,
                reconciliation_id: 1,
                snapshot_digest: DIGEST,
                saved_at: "2026-11-07T00:00:00.000Z",
              },
              workspace: workspace(),
            });
      },
    });
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("checkbox", { name: "Include gear.stl" }));
    await screen.findByText("Saved to the draft. The Build changes only when you accept.");
    const [first, replay] = writes(fetchMock);
    expect(replay!.key).toBe(first!.key);
  });

  it("says a header save whose outcome stays unknown is not confirmed, resending one key", async () => {
    const fetchMock = core({
      write: (path) =>
        path === "/api/v2/plans/2/drafts/header" ? problem(503, "outcome_unknown") : undefined,
    });
    renderAt(fetchMock);
    const name = await screen.findByRole<HTMLInputElement>("textbox", { name: "Name" });
    fireEvent.change(name, { target: { value: "Bracket kit v3" } });
    fireEvent.blur(name);
    expect(
      await screen.findByText(
        /^Save not confirmed: The core could not confirm this save\. Check the field/,
      ),
    ).toBeTruthy();
    expect(name.value).toBe("Bracket kit v3");
    const sent = writes(fetchMock);
    expect(sent).toHaveLength(3);
    expect(new Set(sent.map((write) => write.key)).size).toBe(1);
  });

  it("asks to check again when a preview's outcome is unknown, without Accept's text", async () => {
    renderAt(core({ preview: () => problem(503, "outcome_unknown") }));
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    expect(
      await within(gate).findByText("The core could not answer for certain. Check again."),
    ).toBeTruthy();
    expect(within(gate).queryByText(/Accept went through/)).toBeNull();
  });

  it("resends a lost Part write with its first body after the Plan refetches", async () => {
    const held: (() => void)[] = [];
    let saves = 0;
    const fetchMock = core({
      write: (path) => {
        if (path !== "/api/v2/plans/2/drafts/save") return undefined;
        saves += 1;
        if (saves === 1) {
          return new Promise<Response>((_, reject) => {
            held.push(() => reject(new TypeError("Failed to fetch")));
          });
        }
        return json({
          receipt: {
            profile_id: 2,
            draft_id: 9,
            reconciliation_id: 1,
            snapshot_digest: DIGEST,
            saved_at: "2026-11-07T00:00:00.000Z",
          },
          workspace: workspace(),
        });
      },
    });
    const client = renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("checkbox", { name: "Include gear.stl" }));
    await waitFor(() => expect(held).toHaveLength(1));
    act(() => {
      client.setQueryData<{ draft: { workspace: DraftWorkspace } }>(
        ["core", "plan", 2],
        (data) =>
          data && {
            ...data,
            draft: { ...data.draft, workspace: workspace({ ...DRAFT, lifecycle_version: 3 }) },
          },
      );
      held.splice(0).forEach((reject) => reject());
    });
    await screen.findByText("Saved to the draft. The Build changes only when you accept.");
    const [first, resend] = writes(fetchMock);
    expect(resend!.key).toBe(first!.key);
    expect(resend!.body).toEqual(first!.body);
  });

  it("resends a lost header write with its first body after the Plan refetches", async () => {
    const held: (() => void)[] = [];
    let saves = 0;
    const fetchMock = core({
      write: (path) => {
        if (path !== "/api/v2/plans/2/drafts/header") return undefined;
        saves += 1;
        if (saves === 1) {
          return new Promise<Response>((_, reject) => {
            held.push(() => reject(new TypeError("Failed to fetch")));
          });
        }
        return problem(503, "outcome_unknown");
      },
    });
    const client = renderAt(fetchMock);
    const name = await screen.findByRole<HTMLInputElement>("textbox", { name: "Name" });
    fireEvent.change(name, { target: { value: "Bracket kit v3" } });
    fireEvent.blur(name);
    await waitFor(() => expect(held).toHaveLength(1));
    act(() => {
      client.setQueryData<{ draft: { header: DraftHeaderView } }>(
        ["core", "plan", 2],
        (data) => data && { ...data, draft: { ...data.draft, header: draftHeader(2) } },
      );
      held.splice(0).forEach((reject) => reject());
    });
    await screen.findByText(/^Save not confirmed/);
    const [first, ...resends] = writes(fetchMock);
    expect(resends.length).toBeGreaterThan(0);
    for (const resend of resends) {
      expect(resend.key).toBe(first!.key);
      expect(resend.body).toEqual(first!.body);
    }
  });

  it("shows a refused preview in words", async () => {
    renderAt(core({ preview: () => problem(409, "duplicate_build_name") }));
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    expect(await within(gate).findByText(/Another Build already has this name/)).toBeTruthy();
    expect(within(gate).getByRole("button", { name: "Accept" }).getAttribute("aria-disabled")).toBe(
      "true",
    );
  });
});

describe("GRE-1276 the Accept gate matches printed units first", () => {
  const RECONCILE = "/api/v2/plans/2/drafts/9/reconciliation";
  const MATCHED = "d".repeat(64);
  const unmatched = (): DraftWorkspace => ({
    ...workspace(),
    reconciliation: { kind: "unresolved", conflicts: [] },
  });
  const matched = (): DraftWorkspace => ({
    ...workspace({ ...DRAFT, snapshot_digest: MATCHED }),
    reconciliation: { kind: "ready", reused_units: 4, new_units: 2, surplus_units: 1 },
  });
  const needsMatch = () =>
    json(
      {
        type: "urn:print-partner:problem:conflict",
        title: "Conflict",
        status: 409,
        code: "reconciliation_required",
        reason: "missing",
      },
      409,
    );
  const reconciles = (fetchMock: ReturnType<typeof core>) =>
    writes(fetchMock).filter((sent) => sent.path === RECONCILE);
  const accept = async (gate: HTMLElement) => {
    const button = within(gate).getByRole("button", { name: "Accept" });
    await waitFor(() => expect(button.getAttribute("aria-disabled")).toBeNull());
    fireEvent.click(button);
    await screen.findByText(/Accepted\. The Plan is now version/);
  };

  it("settles the automatic match, resending a lost send with its key, then accepts", async () => {
    let settled = false;
    let sends = 0;
    const fetchMock = core({
      draft: () => (settled ? matched() : unmatched()),
      preview: () => (settled ? json(preview(1)) : needsMatch()),
      write: (path) => {
        if (path === "/api/v2/plans/2/drafts/9/apply") return json(RECEIPT);
        if (path !== RECONCILE) return undefined;
        sends += 1;
        if (sends === 1) return Promise.reject(new TypeError("Failed to fetch"));
        settled = true;
        return json(matched());
      },
    });
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    const done = await within(gate).findByText(
      "Printed units matched: 4 units kept, 2 new units, 1 unit no longer needed.",
    );
    await waitFor(() => expect(document.activeElement).toBe(done));
    const [first, resend] = reconciles(fetchMock);
    expect(first!.method).toBe("PUT");
    expect(first!.key).toBeTruthy();
    expect(first!.body).toEqual({ decisions: [], expected_snapshot_digest: DIGEST });
    expect(resend).toEqual(first);
    expect(within(gate).queryByText(/Another Build/)).toBeNull();
    await accept(gate);
    expect(reconciles(fetchMock)).toHaveLength(2);
  });

  it.each([
    ["Accept", "/api/v2/plans/2/drafts/9/apply"],
    ["the match", RECONCILE],
  ])("retries %s for the draft it was sent for, not one opened since", async (_, path) => {
    const matching = path === RECONCILE;
    let sends = 0;
    let lose = () => {};
    const fetchMock = core({
      draft: matching ? unmatched : workspace,
      ...(matching && { preview: needsMatch }),
      write: (sent) => {
        if (!sent.endsWith(path.slice(path.lastIndexOf("/")))) return undefined;
        sends += 1;
        if (sends > 1) return json(matching ? matched() : RECEIPT);
        return new Promise((_, refuse) => (lose = () => refuse(new TypeError("Failed to fetch"))));
      },
    });
    const client = renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    if (!matching) {
      const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
      await within(gate).findByText(/saves a snapshot/);
      fireEvent.click(within(gate).getByRole("button", { name: "Accept" }));
    }
    await waitFor(() => expect(sends).toBe(1));
    const [write] = client.getMutationCache().findAll({ status: "pending" });
    const shown = () => client.getQueryData<PlanData>(["core", "plan", 2])!.draft!.workspace;
    try {
      act(() => focusManager.setFocused(false));
      lose();
      await waitFor(() => expect(write!.state.isPaused).toBe(true));
      const draft = workspace({ ...DRAFT, draft_id: 17 });
      act(() => {
        client.setQueryData<PlanData>(["core", "plan", 2], (data) => ({
          ...data!,
          draft: { ...data!.draft!, workspace: draft },
        }));
      });
      // The gate now shows draft 17.
      await waitFor(() =>
        expect(client.getQueryState(["core", "accept-preview", 2, 17])).toBeDefined(),
      );
      act(() => focusManager.setFocused(true));
      await waitFor(() => expect(write!.state.status).toBe("success"));
      const [first, retry] = writes(fetchMock);
      expect(first!.path).toBe(path);
      expect(retry).toEqual(first);
      if (matching) expect(shown().draft.draft_id).toBe(17);
    } finally {
      act(() => focusManager.setFocused(undefined));
    }
  });

  it.each([
    ["at once", false],
    ["after a while with none open", true],
  ])("matches a draft that replaced the gate's own %s only when asked", async (_, between) => {
    const next = { ...DRAFT, draft_id: 17 };
    const base = core({
      write: (path) => {
        if (path.endsWith("/apply")) return new Promise(() => {});
        return path.endsWith("/17/reconciliation")
          ? json({ ...matched(), draft: next })
          : undefined;
      },
    });
    const fetchMock = vi.fn((path: string, init?: RequestInit) =>
      path.endsWith("/17/accept-preview") ? Promise.resolve(needsMatch()) : base(path, init),
    );
    const client = renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    let gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    await within(gate).findByText(/saves a snapshot/);
    fireEvent.click(within(gate).getByRole("button", { name: "Accept" }));
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
    const own = client.getQueryData<PlanData>(["core", "plan", 2])!;
    if (between) {
      act(() => void client.setQueryData(["core", "plan", 2], { ...own, draft: null }));
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    }
    act(() => {
      client.setQueryData<PlanData>(["core", "plan", 2], {
        ...own,
        draft: { ...own.draft!, workspace: { ...unmatched(), draft: next } },
      });
    });
    gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    const match = await within(gate).findByRole("button", { name: "Match printed units" });
    await waitFor(() => expect(match.getAttribute("aria-disabled")).toBeNull());
    expect(writes(fetchMock).map(({ path }) => path)).toEqual(["/api/v2/plans/2/drafts/9/apply"]);
    fireEvent.click(match);
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(2));
    expect(writes(fetchMock)[1]!.path).toBe("/api/v2/plans/2/drafts/17/reconciliation");
  });

  it("keeps Accept off and shows the step while the match is saving", async () => {
    const held: ((value: Response) => void)[] = [];
    const fetchMock = core({
      draft: unmatched,
      preview: needsMatch,
      write: (path) =>
        path === RECONCILE ? new Promise<Response>((resolve) => held.push(resolve)) : undefined,
    });
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    await within(gate).findByRole("heading", { name: "Match printed units" });
    await within(gate).findByText("Matching printed units to this draft.");
    const button = within(gate).getByRole("button", { name: "Accept" });
    expect(button.getAttribute("aria-disabled")).toBe("true");
    expect(within(gate).getByText("Match the printed units first.")).toBeTruthy();
    expect(within(gate).queryByRole("button", { name: "Match printed units" })).toBeNull();
    fireEvent.click(button);
    // Let any mutation the click started reach fetch before checking that none did.
    await act(() => new Promise((resolve) => setTimeout(resolve, 20)));
    expect(writes(fetchMock).some((sent) => sent.path.endsWith("/apply"))).toBe(false);
    act(() => held.splice(0).forEach((resolve) => resolve(json(matched()))));
  });

  it("does not open Apply with the double click that stages the draft", async () => {
    const proposal = {
      id: "draft-9",
      plan_id: 2,
      label: "Accept the draft",
      summary: "Accept the draft.",
      params: {},
      staged_by: "synthetic",
      state: "pending",
      created_at: "2026-11-26T15:00:00Z",
      expires_at: "2026-11-26T23:00:00Z",
      depends_on: [],
    };
    renderAt(core({ write: (path) => (path.endsWith("/propose") ? json(proposal) : undefined) }));
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    await within(gate).findByText(/saves a snapshot/);
    const place = newPlace();
    clickAt(within(gate).getByRole("button", { name: "Stage for Apply" }), place);
    clickAt(await within(gate).findByRole("link", { name: "Open Apply" }), place);
    // Let a navigation the click started finish before checking that there was none.
    await act(() => new Promise((resolve) => setTimeout(resolve, 50)));
    expect(gate.isConnected).toBe(true);
  });

  it("changes nothing for a draft that needs no match", async () => {
    const fetchMock = core({
      write: (path) => (path.endsWith("/apply") ? json(RECEIPT) : undefined),
    });
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    await within(gate).findByText(/saves a snapshot/);
    expect(within(gate).queryByRole("heading", { name: "Match printed units" })).toBeNull();
    expect(within(gate).queryByText(/Printed units matched/)).toBeNull();
    await accept(gate);
    expect(reconciles(fetchMock)).toHaveLength(0);
  });

  it("asks the user's decisions in plain words and sends them", async () => {
    let settled = false;
    const conflicted = (): DraftWorkspace => ({
      ...workspace(),
      parts: [part(11, "bracket.stl", true, null), part(12, "gear.stl", true, 4)],
      diff: {
        base_is_current: true,
        added: [],
        changed: [],
        removed: [
          {
            revision_part_id: 20,
            filename: "bracket-old.stl",
            relative_path: "stl/bracket-old.stl",
            source_layer: "base:Kit",
          },
        ],
      },
      reconciliation: {
        kind: "unresolved",
        conflicts: [
          {
            kind: "ambiguous_exact_match",
            target_draft_part_id: 11,
            candidate_revision_part_ids: [11, 20],
          },
          {
            kind: "unsafe_predecessor",
            target_draft_part_id: 12,
            predecessor_revision_part_id: 12,
          },
        ],
      },
    });
    const fetchMock = core({
      draft: () => (settled ? matched() : conflicted()),
      preview: () => (settled ? json(preview(1)) : needsMatch()),
      write: (path) => {
        if (path === "/api/v2/plans/2/drafts/9/apply") return json(RECEIPT);
        if (path !== RECONCILE) return undefined;
        settled = true;
        return json(matched());
      },
    });
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    const ambiguous = await within(gate).findByRole("group", {
      name: "bracket.stl matches more than one Part in the accepted Plan. Which printed units does it keep?",
    });
    const unsafe = within(gate).getByRole("group", {
      name: /^gear\.stl changed since it was accepted/,
    });
    expect(reconciles(fetchMock)).toHaveLength(0);
    const save = within(gate).getByRole("button", { name: "Save these choices" });
    expect(save.getAttribute("aria-disabled")).toBe("true");
    expect(within(gate).getByText("Choose for 2 more Parts first.")).toBeTruthy();
    fireEvent.click(
      within(ambiguous).getByRole("radio", {
        name: "Keep the printed units of the accepted bracket-old.stl (Part 20).",
      }),
    );
    fireEvent.click(
      within(unsafe).getByRole("radio", {
        name: "Keep the units already printed for the accepted gear.stl.",
      }),
    );
    const place = newPlace();
    clickAt(save, place);
    await within(gate).findByText(/^Printed units matched/);
    // A double click does not go on to Accept.
    expect(clickAt(within(gate).getByRole("button", { name: "Accept" }), place)).toBe(false);
    expect(reconciles(fetchMock).map((sent) => sent.body)).toEqual([
      {
        expected_snapshot_digest: DIGEST,
        decisions: [
          {
            kind: "select_exact_predecessor",
            target_draft_part_id: 11,
            predecessor_revision_part_id: 20,
          },
          {
            kind: "accept_prior_completion",
            target_draft_part_id: 12,
            predecessor_revision_part_id: 12,
          },
        ],
      },
    ]);
    await accept(gate);
  });

  it("offers to start over when a choice claims units another Part keeps", async () => {
    const ambiguous = (): DraftWorkspace => ({
      ...workspace(),
      reconciliation: {
        kind: "unresolved",
        conflicts: [
          {
            kind: "ambiguous_exact_match",
            target_draft_part_id: 11,
            candidate_revision_part_ids: [11, 12],
          },
        ],
      },
    });
    const claimed = (): DraftWorkspace => ({
      ...workspace({ ...DRAFT, snapshot_digest: MATCHED }),
      reconciliation: {
        kind: "unresolved",
        conflicts: [
          {
            kind: "predecessor_claimed",
            target_draft_part_id: 12,
            predecessor_revision_part_id: 12,
          },
        ],
      },
    });
    let sends = 0;
    const fetchMock = core({
      draft: () => (sends === 1 ? claimed() : ambiguous()),
      preview: needsMatch,
      write: (path) => {
        if (path !== RECONCILE) return undefined;
        sends += 1;
        return json(sends === 1 ? claimed() : ambiguous());
      },
    });
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    const group = await within(gate).findByRole("group", { name: /^bracket\.stl matches/ });
    fireEvent.click(within(group).getByRole("radio", { name: /accepted gear\.stl \(Part 12\)/ }));
    fireEvent.click(within(gate).getByRole("button", { name: "Save these choices" }));
    expect(
      await within(gate).findByText(
        "gear.stl and another Part both use the printed units of the accepted gear.stl. Only one can keep them. Start the match over to choose again, or change the Parts.",
      ),
    ).toBeTruthy();
    const heading = within(gate).getByRole("heading", { name: "Match printed units" });
    await waitFor(() => expect(document.activeElement).toBe(heading));
    fireEvent.click(within(gate).getByRole("button", { name: "Start the match over" }));
    await within(gate).findByRole("group", { name: /^bracket\.stl matches/ });
    const [first, second] = reconciles(fetchMock);
    expect(first!.body.decisions).toEqual([
      {
        kind: "select_exact_predecessor",
        target_draft_part_id: 11,
        predecessor_revision_part_id: 12,
      },
    ]);
    expect(second!.body).toEqual({ decisions: [], expected_snapshot_digest: MATCHED });
    expect(within(gate).getByRole("button", { name: "Accept" }).getAttribute("aria-disabled")).toBe(
      "true",
    );
  });

  describe("keeps a pick only while it is still one of its Part's options", () => {
    type Conflict = Extract<
      DraftWorkspace["reconciliation"],
      { kind: "unresolved" }
    >["conflicts"][number];
    const UNSAFE_GEAR: Conflict = {
      kind: "unsafe_predecessor",
      target_draft_part_id: 12,
      predecessor_revision_part_id: 12,
    };
    const ambiguousBracket = (candidates: number[]): Conflict => ({
      kind: "ambiguous_exact_match",
      target_draft_part_id: 11,
      candidate_revision_part_ids: candidates,
    });
    const conflicted = (conflicts: Conflict[], digest = DIGEST): DraftWorkspace => ({
      ...workspace({ ...DRAFT, snapshot_digest: digest }),
      parts: [part(11, "bracket.stl", true, null), part(12, "gear.stl", true, 4)],
      diff: {
        base_is_current: true,
        added: [],
        changed: [],
        removed: [20, 30].map((id) => ({
          revision_part_id: id,
          filename: `bracket-${id}.stl`,
          relative_path: `stl/bracket-${id}.stl`,
          source_layer: "base:Kit",
        })),
      },
      reconciliation: { kind: "unresolved", conflicts },
    });

    /** Answers both conflicts, saves, and lets the core come back with `after`. */
    async function answerThenChange(after: Conflict[]) {
      let sends = 0;
      const fetchMock = core({
        draft: () =>
          sends === 0
            ? conflicted([ambiguousBracket([11, 20]), UNSAFE_GEAR])
            : conflicted(after, MATCHED),
        preview: needsMatch,
        write: (path) => {
          if (path !== RECONCILE) return undefined;
          sends += 1;
          return json(conflicted(after, MATCHED));
        },
      });
      renderAt(fetchMock);
      fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
      const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
      const bracket = await within(gate).findByRole("group", { name: /^bracket\.stl / });
      fireEvent.click(within(bracket).getByRole("radio", { name: /bracket-20\.stl \(Part 20\)/ }));
      const gear = within(gate).getByRole("group", { name: /^gear\.stl changed/ });
      fireEvent.click(within(gear).getByRole("radio", { name: /^Keep the units already printed/ }));
      fireEvent.click(within(gate).getByRole("button", { name: "Save these choices" }));
      await waitFor(() => expect(sends).toBe(1));
      return { gate, fetchMock };
    }

    const checked = (group: HTMLElement) =>
      within(group)
        .getAllByRole<HTMLInputElement>("radio")
        .filter((radio) => radio.checked);
    const save = (gate: HTMLElement) =>
      within(gate).getByRole("button", { name: "Save these choices" });

    it("drops the pick when the conflict's kind changes, and Save waits for a new one", async () => {
      const { gate, fetchMock } = await answerThenChange([
        { kind: "unsafe_predecessor", target_draft_part_id: 11, predecessor_revision_part_id: 20 },
        UNSAFE_GEAR,
      ]);
      const bracket = await within(gate).findByRole("group", { name: /^bracket\.stl changed/ });
      expect(checked(bracket)).toHaveLength(0);
      expect(save(gate).getAttribute("aria-disabled")).toBe("true");
      expect(within(gate).getByText("Choose for 1 more Part first.")).toBeTruthy();
      fireEvent.click(save(gate));
      await act(() => new Promise((resolve) => setTimeout(resolve, 20)));
      expect(reconciles(fetchMock)).toHaveLength(1);
      fireEvent.click(
        within(bracket).getByRole("radio", { name: /^Keep the units already printed/ }),
      );
      await waitFor(() => expect(save(gate).getAttribute("aria-disabled")).toBeNull());
    });

    it("drops the pick when the same kind comes back with other candidates", async () => {
      const { gate } = await answerThenChange([ambiguousBracket([11, 30]), UNSAFE_GEAR]);
      const bracket = await within(gate).findByRole("group", { name: /^bracket\.stl matches/ });
      await within(bracket).findByRole("radio", { name: /bracket-30\.stl \(Part 30\)/ });
      expect(checked(bracket)).toHaveLength(0);
      expect(save(gate).getAttribute("aria-disabled")).toBe("true");
    });

    it("keeps the picks of conflicts that come back unchanged", async () => {
      const { gate, fetchMock } = await answerThenChange([ambiguousBracket([11, 20]), UNSAFE_GEAR]);
      await waitFor(() => expect(save(gate).getAttribute("aria-disabled")).toBeNull());
      const bracket = within(gate).getByRole("group", { name: /^bracket\.stl matches/ });
      expect(checked(bracket).map((radio) => radio.labels?.[0]?.textContent)).toEqual([
        "Keep the printed units of the accepted bracket-20.stl (Part 20).",
      ]);
      fireEvent.click(save(gate));
      await waitFor(() => expect(reconciles(fetchMock)).toHaveLength(2));
      expect(reconciles(fetchMock)[1]!.body.decisions).toEqual(
        reconciles(fetchMock)[0]!.body.decisions,
      );
    });
  });

  it("asks to match again when the preview still needs it after a match, without a loop", async () => {
    let sends = 0;
    const fetchMock = core({
      // The workspace says the draft is matched, so the tab thinks it is settled.
      draft: matched,
      preview: () => (sends >= 2 ? json(preview(1)) : needsMatch()),
      write: (path) => {
        if (path === "/api/v2/plans/2/drafts/9/apply") return json(RECEIPT);
        if (path !== RECONCILE) return undefined;
        sends += 1;
        return json(matched());
      },
    });
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    await within(gate).findByText(
      "The core still asks for the printed units to be matched. Match them again.",
    );
    expect(sends).toBe(1);
    expect(within(gate).getByRole("button", { name: "Accept" }).getAttribute("aria-disabled")).toBe(
      "true",
    );
    fireEvent.click(within(gate).getByRole("button", { name: "Match printed units" }));
    await within(gate).findByText(/^Printed units matched/);
    const [first, second] = reconciles(fetchMock);
    expect(second!.key).not.toBe(first!.key);
    expect(second!.body.expected_snapshot_digest).toBe(MATCHED);
    await accept(gate);
    expect(sends).toBe(2);
  });

  it("previews again and shows the match step when Accept answers reconciliation_required", async () => {
    let previews = 0;
    let settled = false;
    const fetchMock = core({
      draft: () => (settled ? matched() : workspace()),
      preview: () => {
        previews += 1;
        return previews === 1 || settled ? json(preview(1)) : needsMatch();
      },
      write: (path) => {
        if (path === RECONCILE) {
          settled = true;
          return json(matched());
        }
        if (path !== "/api/v2/plans/2/drafts/9/apply") return undefined;
        return settled
          ? json(RECEIPT)
          : json(
              {
                type: "urn:print-partner:problem:domain",
                title: "Unprocessable",
                status: 422,
                code: "reconciliation_required",
                reason: "unresolved",
              },
              422,
            );
      },
    });
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    await within(gate).findByText(/saves a snapshot/);
    fireEvent.click(within(gate).getByRole("button", { name: "Accept" }));
    await within(gate).findByText(/Accept needs the printed units matched/);
    await within(gate).findByText(/^Printed units matched/);
    await accept(gate);
    const applies = writes(fetchMock).filter((sent) => sent.path.endsWith("/apply"));
    expect(applies).toHaveLength(2);
    expect(applies[1]!.key).not.toBe(applies[0]!.key);
  });
});

describe("UI6-05 keyboard, focus, disabled reasons and states", () => {
  it("opens the gate with focus inside and returns focus on Escape", async () => {
    renderAt(core());
    const open = await screen.findByRole("button", { name: "Review and accept" });
    open.focus();
    fireEvent.click(open);
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    await waitFor(() => expect(gate.contains(document.activeElement)).toBe(true));
    fireEvent.keyDown(document.activeElement!, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(document.activeElement).toBe(open);
  });

  it("turns every change off offline, with the reason", async () => {
    let down = false;
    const handler = core();
    const fetchMock = vi.fn((path: string, init?: RequestInit) =>
      down ? Promise.reject(new TypeError("Failed to fetch")) : handler(path, init),
    );
    vi.useFakeTimers({ shouldAdvanceTime: true });
    renderAt(fetchMock as unknown as ReturnType<typeof core>);
    await screen.findByRole("textbox", { name: "Name" });
    down = true;
    await act(() => vi.advanceTimersByTimeAsync(31_000));
    await waitFor(() => expect(screen.getByText("Offline")).toBeTruthy());
    expect(field("Name").readOnly).toBe(true);
    const review = screen.getByRole("button", { name: "Review and accept" });
    expect(review.getAttribute("aria-disabled")).toBe("true");
    expect(screen.getAllByText(OFFLINE_REASON).length).toBeGreaterThan(0);
    const describedBy = (element: HTMLElement) =>
      (element.getAttribute("aria-describedby") ?? "")
        .split(" ")
        .map((id) => document.getElementById(id)?.textContent)
        .join(" ");
    const include = screen.getByRole("checkbox", { name: "Include gear.stl" });
    expect(describedBy(include)).toBe(OFFLINE_REASON);
    expect(describedBy(screen.getByRole("textbox", { name: /Quantity of gear\.stl/ }))).toBe(
      OFFLINE_REASON,
    );
    fireEvent.click(include);
    expect(fetchMock.mock.calls.some(([, init]) => init?.method && init.method !== "GET")).toBe(
      false,
    );
  });

  it("says it could not load and offers Retry", async () => {
    let fail = true;
    const handler = core();
    const fetchMock = vi.fn((path: string, init?: RequestInit) =>
      fail && path === "/api/v2/plans/2/drafts"
        ? Promise.resolve(json({ type: "about:blank", title: "Error", status: 500 }, 500))
        : handler(path, init),
    );
    renderAt(fetchMock as unknown as ReturnType<typeof core>);
    expect(await screen.findByText("Could not load Plan.", {}, { timeout: 5000 })).toBeTruthy();
    fail = false;
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByRole("textbox", { name: "Name" })).toBeTruthy();
  });
});

describe("GRE-1183 rapid Plan edits stay draft-only through every failure", () => {
  it("keeps intent, the draft and Part identities through a lost reply, a refusal and a retry", async () => {
    // A core that holds one open draft and commits each new key once.
    let lifecycle = 2;
    const included = { "bracket.stl": true, "gear.stl": false };
    let bracket: number | null = null;
    let gear = 4;
    const digest = () => lifecycle.toString(16).repeat(64);
    const current = (): DraftWorkspace => ({
      ...workspace({ ...DRAFT, lifecycle_version: lifecycle, snapshot_digest: digest() }),
      parts: [
        part(11, "bracket.stl", included["bracket.stl"], bracket),
        part(12, "gear.stl", included["gear.stl"], gear),
      ],
    });
    const receipts = new Map<string, unknown>();
    const commits: string[] = [];
    let lose = true;
    let otherWindow = true;
    const fetchMock = core({
      draft: current,
      write: (path, init) => {
        if (path !== "/api/v2/plans/2/drafts/save") return undefined;
        const key = new Headers(init!.headers).get("idempotency-key")!;
        const replay = receipts.get(key);
        if (replay) return json({ receipt: replay, workspace: current() });
        const body = JSON.parse(String(init!.body));
        const [decision] = body.decisions;
        if (decision.kind === "set_quantity_override" && otherWindow) {
          // Another window saves the draft just before this edit lands.
          otherWindow = false;
          gear = 6;
          lifecycle += 1;
        }
        if (body.expected_draft.lifecycle_version !== lifecycle) {
          return problem(409, "draft_changed");
        }
        const file = decision.target.part_key as keyof typeof included;
        if (decision.kind === "set_included") included[file] = decision.value;
        else bracket = decision.value;
        lifecycle += 1;
        commits.push(key);
        const receipt = {
          profile_id: 2,
          draft_id: 9,
          reconciliation_id: commits.length,
          snapshot_digest: digest(),
          saved_at: "2026-11-18T00:00:00.000Z",
        };
        receipts.set(key, receipt);
        if (lose) {
          // The first save commits, but its reply never arrives.
          lose = false;
          return Promise.reject(new TypeError("Failed to fetch"));
        }
        return json({ receipt, workspace: current() });
      },
    });
    const client = renderAt(fetchMock);
    const gearBox = await screen.findByRole<HTMLInputElement>("checkbox", {
      name: "Include gear.stl",
    });
    const bracketBox = screen.getByRole<HTMLInputElement>("checkbox", {
      name: "Include bracket.stl",
    });
    const quantity = screen.getByRole<HTMLInputElement>("textbox", {
      name: /Quantity of bracket\.stl/,
    });

    // Three edits before the first save answers.
    fireEvent.click(gearBox);
    fireEvent.change(quantity, { target: { value: "5" } });
    fireEvent.keyDown(quantity, { key: "Enter" });
    fireEvent.click(bracketBox);

    await waitFor(() => expect(commits).toHaveLength(2));
    await screen.findByText(
      "Saved to the draft. The Build changes only when you accept. Still not saved: stl/bracket.stl quantity: 5. Make the change again.",
    );
    // The lost save committed once, so the box keeps it; the later click stays too.
    expect(gearBox.checked).toBe(true);
    expect(bracketBox.checked).toBe(false);
    // The refused quantity stays typed, and Enter sends it again against the newer draft.
    expect(quantity.value).toBe("5");
    fireEvent.keyDown(quantity, { key: "Enter" });
    await waitFor(() => expect(commits).toHaveLength(3));
    await screen.findByText("Saved to the draft. The Build changes only when you accept.");

    const sent = writes(fetchMock);
    // Only draft autosave: no publishing Save, Accept, abandon or recompute.
    expect(sent.every((w) => w.path === "/api/v2/plans/2/drafts/save")).toBe(true);
    const [lost, resend, refused, toggle, again] = sent;
    expect(sent).toHaveLength(5);
    expect(resend).toEqual(lost);
    expect(refused!.key).not.toBe(lost!.key);
    expect(again!.key).not.toBe(refused!.key);
    expect(commits).toEqual([lost!.key, toggle!.key, again!.key]);
    // Each write names the draft the previous answer or refetch left.
    expect(sent.map((w) => w.body.expected_draft.lifecycle_version)).toEqual([2, 2, 3, 4, 5]);
    expect(sent.map((w) => w.body.expected_draft.snapshot_digest)).toEqual(
      [2, 2, 3, 4, 5].map((v) => v.toString(16).repeat(64)),
    );
    expect(new Set(sent.map((w) => w.body.expected_draft.draft_id))).toEqual(new Set([9]));
    expect(sent.map((w) => w.body.decisions)).toEqual([
      [{ kind: "set_included", target: target("gear.stl"), value: true }],
      [{ kind: "set_included", target: target("gear.stl"), value: true }],
      [{ kind: "set_quantity_override", target: target("bracket.stl"), value: 5 }],
      [{ kind: "set_included", target: target("bracket.stl"), value: false }],
      [{ kind: "set_quantity_override", target: target("bracket.stl"), value: 5 }],
    ]);
    // The same draft and Parts remain, with every edit and the other window's save.
    const plan = client.getQueryData<{ draft: { workspace: DraftWorkspace } }>(["core", "plan", 2]);
    expect(plan!.draft.workspace.draft.draft_id).toBe(9);
    expect(
      plan!.draft.workspace.parts.map((p) => [p.draft_part_id, p.included, p.quantity_override]),
    ).toEqual([
      [11, false, 5],
      [12, true, 6],
    ]);
  });

  it("keeps a refused quantity when another window saved the same Part, and Enter sends it", async () => {
    let lifecycle = 2;
    let bracket: number | null = null;
    let otherWindow = true;
    const current = (): DraftWorkspace => ({
      ...workspace({ ...DRAFT, lifecycle_version: lifecycle }),
      parts: [part(11, "bracket.stl", true, bracket), part(12, "gear.stl", false, 4)],
    });
    const fetchMock = core({
      draft: current,
      write: (path, init) => {
        if (path !== "/api/v2/plans/2/drafts/save") return undefined;
        const body = JSON.parse(String(init!.body));
        if (otherWindow) {
          // Another window saves 6 to the same Part just before this edit lands.
          otherWindow = false;
          bracket = 6;
          lifecycle += 1;
        }
        if (body.expected_draft.lifecycle_version !== lifecycle) {
          return problem(409, "draft_changed");
        }
        bracket = body.decisions[0].value;
        lifecycle += 1;
        return json({
          receipt: {
            profile_id: 2,
            draft_id: 9,
            reconciliation_id: 1,
            snapshot_digest: DIGEST,
            saved_at: "2026-11-18T00:00:00.000Z",
          },
          workspace: current(),
        });
      },
    });
    const client = renderAt(fetchMock);
    const quantity = await screen.findByRole<HTMLInputElement>("textbox", {
      name: /Quantity of bracket\.stl/,
    });
    fireEvent.change(quantity, { target: { value: "5" } });
    fireEvent.keyDown(quantity, { key: "Enter" });
    await screen.findByText(/^Not saved: The draft changed somewhere else/);
    await waitFor(() =>
      expect(
        client.getQueryData<{ draft: { workspace: DraftWorkspace } }>(["core", "plan", 2])!.draft
          .workspace.parts[0]!.quantity_override,
      ).toBe(6),
    );
    expect(quantity.value).toBe("5");
    fireEvent.keyDown(quantity, { key: "Enter" });
    await screen.findByText("Saved to the draft. The Build changes only when you accept.");
    const [refused, again] = writes(fetchMock);
    expect(writes(fetchMock)).toHaveLength(2);
    expect(again!.key).not.toBe(refused!.key);
    expect(again!.body.expected_draft.lifecycle_version).toBe(3);
    expect(again!.body.decisions).toEqual([
      { kind: "set_quantity_override", target: target("bracket.stl"), value: 5 },
    ]);
    expect(quantity.value).toBe("5");
    expect(bracket).toBe(5);
  });

  it("keeps a refused header field when another window saved the same field, and blur sends it", async () => {
    let saved = draftHeader(1);
    let otherWindow = true;
    const inner = core();
    const fetchMock = vi.fn((path: string, init?: RequestInit) => {
      if (path === "/api/v2/plans/2/drafts/9/header") return Promise.resolve(json(saved));
      if (path !== "/api/v2/plans/2/drafts/header" || init?.method !== "PUT") {
        return inner(path, init);
      }
      const body = JSON.parse(String(init.body));
      const bump = (header: typeof body.header) => ({
        ...saved,
        draft: { ...saved.draft!, header, header_version: saved.draft!.header_version + 1 },
      });
      if (otherWindow) {
        // Another window renames the Build just before this edit lands.
        otherWindow = false;
        saved = bump({ ...saved.draft!.header, name: "Bracket kit v4" });
      }
      if (body.expected_header_version !== saved.draft!.header_version) {
        return Promise.resolve(problem(409, "header_changed"));
      }
      saved = bump(body.header);
      return Promise.resolve(
        json({ receipt: { profile_id: 2, draft_id: 9, header: saved.draft }, header: saved }),
      );
    });
    const sent = () => writes(fetchMock as unknown as ReturnType<typeof core>);
    renderAt(fetchMock as unknown as ReturnType<typeof core>);
    const name = await screen.findByRole<HTMLInputElement>("textbox", { name: "Name" });
    fireEvent.change(name, { target: { value: "Bracket kit v3" } });
    fireEvent.blur(name);
    await screen.findByText(/^Not saved/);
    await waitFor(() =>
      expect(
        fetchMock.mock.calls.filter(([path]) => path === "/api/v2/plans/2/drafts/9/header").length,
      ).toBeGreaterThan(1),
    );
    await act(async () => {});
    expect(name.value).toBe("Bracket kit v3");
    fireEvent.blur(name);
    await screen.findByText(/Saved to the draft/);
    expect(sent()).toHaveLength(2);
    expect(sent()[1]!.body).toMatchObject({
      expected_header_version: 2,
      header: { name: "Bracket kit v3", customer: "Acme" },
    });
    expect(name.value).toBe("Bracket kit v3");
    expect(saved.draft!.header.name).toBe("Bracket kit v3");
  });

  it("shows another window's newer quantity after a confirmed save, and a blur sends nothing", async () => {
    let lifecycle = 2;
    let bracket: number | null = null;
    const current = (): DraftWorkspace => ({
      ...workspace({ ...DRAFT, lifecycle_version: lifecycle }),
      parts: [part(11, "bracket.stl", true, bracket), part(12, "gear.stl", false, 4)],
    });
    const fetchMock = core({
      draft: current,
      write: (path, init) => {
        if (path !== "/api/v2/plans/2/drafts/save") return undefined;
        bracket = JSON.parse(String(init!.body)).decisions[0].value;
        lifecycle += 1;
        const confirmed = current();
        // Another window saves 6 to the same Part before this tab refetches.
        bracket = 6;
        lifecycle += 1;
        return json({
          receipt: {
            profile_id: 2,
            draft_id: 9,
            reconciliation_id: 1,
            snapshot_digest: DIGEST,
            saved_at: "2026-11-18T00:00:00.000Z",
          },
          workspace: confirmed,
        });
      },
    });
    renderAt(fetchMock);
    const quantity = await screen.findByRole<HTMLInputElement>("textbox", {
      name: /Quantity of bracket\.stl/,
    });
    fireEvent.change(quantity, { target: { value: "5" } });
    fireEvent.keyDown(quantity, { key: "Enter" });
    await screen.findByText("Saved to the draft. The Build changes only when you accept.");
    await waitFor(() => expect(quantity.value).toBe("6"));
    fireEvent.blur(quantity);
    fireEvent.keyDown(quantity, { key: "Enter" });
    await act(async () => {});
    expect(writes(fetchMock)).toHaveLength(1);
    expect(bracket).toBe(6);
  });

  it("shows another window's newer header after a confirmed save, and a blur sends nothing", async () => {
    let saved = draftHeader(1);
    const inner = core();
    const fetchMock = vi.fn((path: string, init?: RequestInit) => {
      if (path === "/api/v2/plans/2/drafts/9/header") return Promise.resolve(json(saved));
      if (path !== "/api/v2/plans/2/drafts/header" || init?.method !== "PUT") {
        return inner(path, init);
      }
      const bump = (header: BuildHeaderView["build"]) => ({
        ...saved,
        draft: { ...saved.draft!, header, header_version: saved.draft!.header_version + 1 },
      });
      saved = bump(JSON.parse(String(init.body)).header);
      const confirmed = saved;
      // Another window renames the Build before this tab refetches.
      saved = bump({ ...saved.draft!.header, name: "Bracket kit v4" });
      return Promise.resolve(
        json({
          receipt: { profile_id: 2, draft_id: 9, header: confirmed.draft },
          header: confirmed,
        }),
      );
    });
    renderAt(fetchMock as unknown as ReturnType<typeof core>);
    const name = await screen.findByRole<HTMLInputElement>("textbox", { name: "Name" });
    fireEvent.change(name, { target: { value: "Bracket kit v3" } });
    fireEvent.blur(name);
    await screen.findByText(/Saved to the draft/);
    await waitFor(() => expect(name.value).toBe("Bracket kit v4"));
    fireEvent.blur(name);
    await act(async () => {});
    expect(writes(fetchMock as unknown as ReturnType<typeof core>)).toHaveLength(1);
    expect(saved.draft!.header.name).toBe("Bracket kit v4");
  });

  it("follows another window that restores the quantity after a confirmed save, and sends nothing", async () => {
    let lifecycle = 2;
    let bracket: number | null = null;
    const current = (): DraftWorkspace => ({
      ...workspace({ ...DRAFT, lifecycle_version: lifecycle }),
      parts: [part(11, "bracket.stl", true, bracket), part(12, "gear.stl", false, 4)],
    });
    const fetchMock = core({
      draft: current,
      write: (path, init) => {
        if (path !== "/api/v2/plans/2/drafts/save") return undefined;
        bracket = JSON.parse(String(init!.body)).decisions[0].value;
        lifecycle += 1;
        const confirmed = current();
        // Another window clears the quantity again before this tab refetches.
        bracket = null;
        lifecycle += 1;
        return json({
          receipt: {
            profile_id: 2,
            draft_id: 9,
            reconciliation_id: 1,
            snapshot_digest: DIGEST,
            saved_at: "2026-11-18T00:00:00.000Z",
          },
          workspace: confirmed,
        });
      },
    });
    renderAt(fetchMock);
    const quantity = await screen.findByRole<HTMLInputElement>("textbox", {
      name: /Quantity of bracket\.stl/,
    });
    fireEvent.change(quantity, { target: { value: "5" } });
    fireEvent.keyDown(quantity, { key: "Enter" });
    await screen.findByText("Saved to the draft. The Build changes only when you accept.");
    await waitFor(() => expect(quantity.value).toBe(""));
    fireEvent.blur(quantity);
    fireEvent.keyDown(quantity, { key: "Enter" });
    await act(async () => {});
    expect(writes(fetchMock)).toHaveLength(1);
    expect(bracket).toBe(null);
  });

  it("follows another window that restores the name after a confirmed save, and sends nothing", async () => {
    let saved = draftHeader(1);
    const inner = core();
    const fetchMock = vi.fn((path: string, init?: RequestInit) => {
      if (path === "/api/v2/plans/2/drafts/9/header") return Promise.resolve(json(saved));
      if (path !== "/api/v2/plans/2/drafts/header" || init?.method !== "PUT") {
        return inner(path, init);
      }
      const bump = (header: BuildHeaderView["build"]) => ({
        ...saved,
        draft: { ...saved.draft!, header, header_version: saved.draft!.header_version + 1 },
      });
      saved = bump(JSON.parse(String(init.body)).header);
      const confirmed = saved;
      // Another window puts the old name back before this tab refetches.
      saved = bump({ ...saved.draft!.header, name: "Bracket kit v2" });
      return Promise.resolve(
        json({
          receipt: { profile_id: 2, draft_id: 9, header: confirmed.draft },
          header: confirmed,
        }),
      );
    });
    renderAt(fetchMock as unknown as ReturnType<typeof core>);
    const name = await screen.findByRole<HTMLInputElement>("textbox", { name: "Name" });
    fireEvent.change(name, { target: { value: "Bracket kit v3" } });
    fireEvent.blur(name);
    await screen.findByText(/Saved to the draft/);
    await waitFor(() => expect(name.value).toBe("Bracket kit v2"));
    fireEvent.blur(name);
    await act(async () => {});
    expect(writes(fetchMock as unknown as ReturnType<typeof core>)).toHaveLength(1);
    expect(saved.draft!.header.name).toBe("Bracket kit v2");
  });

  it("retries a refused queued field alone, keeping a newer value another window saved", async () => {
    let saved = draftHeader(1);
    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => (release = resolve));
    const inner = core();
    const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
      if (path === "/api/v2/plans/2/drafts/9/header") return json(saved);
      if (path !== "/api/v2/plans/2/drafts/header" || init?.method !== "PUT") {
        return inner(path, init);
      }
      const body = JSON.parse(String(init.body));
      const bump = (header: BuildHeaderView["build"]) => ({
        ...saved,
        draft: { ...saved.draft!, header, header_version: saved.draft!.header_version + 1 },
      });
      const sent = writes(fetchMock as unknown as ReturnType<typeof core>).length;
      if (sent === 1) await held;
      if (sent === 2) {
        // Another window renames the Build just before the queued Customer edit lands.
        saved = bump({ ...saved.draft!.header, name: "Bracket kit v4" });
      }
      if (body.expected_header_version !== saved.draft!.header_version) {
        return problem(409, "header_changed");
      }
      saved = bump(body.header);
      return json({ receipt: { profile_id: 2, draft_id: 9, header: saved.draft }, header: saved });
    });
    const sent = () => writes(fetchMock as unknown as ReturnType<typeof core>);
    renderAt(fetchMock as unknown as ReturnType<typeof core>);
    const name = await screen.findByRole<HTMLInputElement>("textbox", { name: "Name" });
    const customer = field("Customer");
    fireEvent.change(name, { target: { value: "Bracket kit v3" } });
    fireEvent.blur(name);
    await waitFor(() => expect(sent()).toHaveLength(1));
    fireEvent.change(customer, { target: { value: "Beta" } });
    fireEvent.blur(customer);
    release();
    await screen.findByText(/^Not saved/);
    await waitFor(() => expect(name.value).toBe("Bracket kit v4"));
    expect(customer.value).toBe("Beta");
    fireEvent.blur(customer);
    await screen.findByText(/Saved to the draft/);
    expect(sent()).toHaveLength(3);
    expect(sent()[2]!.body).toMatchObject({
      expected_header_version: 3,
      header: { name: "Bracket kit v4", customer: "Beta" },
    });
    expect(saved.draft!.header).toMatchObject({ name: "Bracket kit v4", customer: "Beta" });
    expect(name.value).toBe("Bracket kit v4");
  });

  it("sends a queued field over a newer value another window saved before it started", async () => {
    let saved = draftHeader(1);
    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => (release = resolve));
    let otherWindow = false;
    const bump = (header: BuildHeaderView["build"]) => ({
      ...saved,
      draft: { ...saved.draft!, header, header_version: saved.draft!.header_version + 1 },
    });
    const inner = core();
    const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
      if (path === "/api/v2/plans/2/drafts/9/header") {
        if (otherWindow) {
          // Another window renames the Build before this tab's refetch reads the header.
          otherWindow = false;
          saved = bump({ ...saved.draft!.header, name: "Bracket kit v4" });
        }
        return json(saved);
      }
      if (path !== "/api/v2/plans/2/drafts/header" || init?.method !== "PUT") {
        return inner(path, init);
      }
      const body = JSON.parse(String(init.body));
      if (writes(fetchMock as unknown as ReturnType<typeof core>).length === 1) {
        await held;
        otherWindow = true;
      }
      if (body.expected_header_version !== saved.draft!.header_version) {
        return problem(409, "header_changed");
      }
      saved = bump(body.header);
      return json({ receipt: { profile_id: 2, draft_id: 9, header: saved.draft }, header: saved });
    });
    const sent = () => writes(fetchMock as unknown as ReturnType<typeof core>);
    renderAt(fetchMock as unknown as ReturnType<typeof core>);
    const name = await screen.findByRole<HTMLInputElement>("textbox", { name: "Name" });
    const customer = field("Customer");
    fireEvent.change(name, { target: { value: "Bracket kit v3" } });
    fireEvent.blur(name);
    await waitFor(() => expect(sent()).toHaveLength(1));
    fireEvent.change(customer, { target: { value: "Beta" } });
    fireEvent.blur(customer);
    release();
    await waitFor(() => expect(sent()).toHaveLength(2));
    await screen.findByText(/Saved to the draft/);
    expect(sent()[1]!.body).toMatchObject({
      expected_header_version: 3,
      header: { name: "Bracket kit v4", customer: "Beta" },
    });
    expect(saved.draft!.header).toMatchObject({ name: "Bracket kit v4", customer: "Beta" });
    await waitFor(() => expect(name.value).toBe("Bracket kit v4"));
  });

  it("sends nothing for a field typed back to its saved value while another field saves", async () => {
    let saved = draftHeader(1);
    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => (release = resolve));
    let otherWindow = false;
    const bump = (header: BuildHeaderView["build"]) => ({
      ...saved,
      draft: { ...saved.draft!, header, header_version: saved.draft!.header_version + 1 },
    });
    const inner = core();
    const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
      if (path === "/api/v2/plans/2/drafts/9/header") {
        if (otherWindow) {
          // Another window changes the Customer before this tab's refetch reads the header.
          otherWindow = false;
          saved = bump({ ...saved.draft!.header, customer: "Gamma" });
        }
        return json(saved);
      }
      if (path !== "/api/v2/plans/2/drafts/header" || init?.method !== "PUT") {
        return inner(path, init);
      }
      const body = JSON.parse(String(init.body));
      if (writes(fetchMock as unknown as ReturnType<typeof core>).length === 1) {
        await held;
        otherWindow = true;
      }
      if (body.expected_header_version !== saved.draft!.header_version) {
        return problem(409, "header_changed");
      }
      saved = bump(body.header);
      return json({ receipt: { profile_id: 2, draft_id: 9, header: saved.draft }, header: saved });
    });
    const sent = () => writes(fetchMock as unknown as ReturnType<typeof core>);
    renderAt(fetchMock as unknown as ReturnType<typeof core>);
    const name = await screen.findByRole<HTMLInputElement>("textbox", { name: "Name" });
    const customer = field("Customer");
    fireEvent.change(name, { target: { value: "Bracket kit v3" } });
    fireEvent.blur(name);
    await waitFor(() => expect(sent()).toHaveLength(1));
    fireEvent.change(customer, { target: { value: "Beta" } });
    fireEvent.change(customer, { target: { value: "Acme" } });
    fireEvent.blur(customer);
    release();
    await screen.findByText(/Saved to the draft/);
    await waitFor(() => expect(customer.value).toBe("Gamma"));
    await act(async () => {});
    expect(sent()).toHaveLength(1);
    expect(saved.draft!.header).toMatchObject({ name: "Bracket kit v3", customer: "Gamma" });
    expect(name.value).toBe("Bracket kit v3");
  });

  it("lets the core refuse a queued write that names the cached draft after a failed refetch", async () => {
    let lifecycle = 2;
    let gear = false;
    let bracket: number | null = null;
    let reads = true;
    const current = (): DraftWorkspace => ({
      ...workspace({ ...DRAFT, lifecycle_version: lifecycle }),
      parts: [part(11, "bracket.stl", true, bracket), part(12, "gear.stl", gear, 4)],
    });
    const plan = core({
      draft: current,
      write: (path, init) => {
        if (path !== "/api/v2/plans/2/drafts/save") return undefined;
        const body = JSON.parse(String(init!.body));
        if (reads) {
          // Another window saves the draft, then this tab's reads start to fail.
          reads = false;
          lifecycle += 1;
        }
        if (body.expected_draft.lifecycle_version !== lifecycle) {
          return problem(409, "draft_changed");
        }
        const [decision] = body.decisions;
        if (decision.kind === "set_included") gear = decision.value;
        else bracket = decision.value;
        lifecycle += 1;
        return json({
          receipt: {
            profile_id: 2,
            draft_id: 9,
            reconciliation_id: 1,
            snapshot_digest: DIGEST,
            saved_at: "2026-11-18T00:00:00.000Z",
          },
          workspace: current(),
        });
      },
    });
    const fetchMock = vi.fn((path: string, init?: RequestInit) =>
      !reads && !init?.method && path !== "/health"
        ? Promise.resolve(problem(500, "internal"))
        : plan(path, init),
    ) as unknown as ReturnType<typeof core>;
    renderAt(fetchMock);
    const gearBox = await screen.findByRole<HTMLInputElement>("checkbox", {
      name: "Include gear.stl",
    });
    const quantity = screen.getByRole<HTMLInputElement>("textbox", {
      name: /Quantity of bracket\.stl/,
    });
    fireEvent.click(gearBox);
    fireEvent.change(quantity, { target: { value: "5" } });
    fireEvent.keyDown(quantity, { key: "Enter" });
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(2));
    await screen.findByText(/^Not saved: The draft changed somewhere else/);
    expect(writes(fetchMock).map((w) => w.body.expected_draft.lifecycle_version)).toEqual([2, 2]);
    expect(gear).toBe(false);
    expect(bracket).toBe(null);
    expect(lifecycle).toBe(3);
    expect(quantity.value).toBe("5");
    expect(writes(fetchMock).some((w) => w.path.endsWith("/apply"))).toBe(false);
  });
});

const target = (file: string) => ({
  part_key: file,
  relative_path: `stl/${file}`,
  source_layer: "base:Kit",
});

describe("Plan writes and preview with real loopback redirect servers", () => {
  let servers: Awaited<ReturnType<typeof redirectServers>>;
  beforeAll(async () => {
    servers = await redirectServers({ ok: true });
  });
  afterAll(() => servers.close());

  it.each([307, 308] as const)(
    "saveDraftHeader %i reaches the core once, is not followed or auto-retried, and reports Save not confirmed",
    async (status) => {
      servers.redirectWith(status);
      const fetchMock = core({
        write: (path, init) =>
          path === "/api/v2/plans/2/drafts/header" ? servers.forward(path, init) : undefined,
      });
      renderAt(fetchMock);
      const name = await screen.findByRole<HTMLInputElement>("textbox", { name: "Name" });
      fireEvent.change(name, { target: { value: "Bracket kit v3" } });
      fireEvent.keyDown(name, { key: "Enter" });
      await screen.findByText(/^Save not confirmed:/);
      expect(servers.first).toEqual(["PUT /api/v2/plans/2/drafts/header"]);
      expect(servers.destination).toEqual([]);
      expect(writes(fetchMock)).toHaveLength(1);
    },
  );

  it.each([307, 308] as const)(
    "autosaveDraft %i reaches the core once, is not followed or auto-retried, and reports Save not confirmed",
    async (status) => {
      servers.redirectWith(status);
      const fetchMock = core({
        write: (path, init) =>
          path === "/api/v2/plans/2/drafts/save" ? servers.forward(path, init) : undefined,
      });
      renderAt(fetchMock);
      const gearBox = await screen.findByRole<HTMLInputElement>("checkbox", {
        name: "Include gear.stl",
      });
      fireEvent.click(gearBox);
      await screen.findByText(/^Save not confirmed:/);
      expect(servers.first).toEqual(["POST /api/v2/plans/2/drafts/save"]);
      expect(servers.destination).toEqual([]);
      expect(writes(fetchMock)).toHaveLength(1);
    },
  );

  it.each([307, 308] as const)(
    "acceptDraft %i reaches the core once, is not followed or auto-retried, and keeps the same key on manual Accept",
    async (status) => {
      servers.redirectWith(status);
      let redirectAccept = true;
      const fetchMock = core({
        write: (path, init) => {
          if (path !== "/api/v2/plans/2/drafts/9/apply") return undefined;
          return redirectAccept ? servers.forward(path, init) : json(RECEIPT);
        },
      });
      renderAt(fetchMock);
      fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
      const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
      const acceptButton = await within(gate).findByRole("button", { name: /^Accept$/ });
      await waitFor(() => expect(acceptButton.getAttribute("aria-disabled")).toBeNull());
      fireEvent.click(acceptButton);
      const alert = await within(gate).findByRole("alert");
      expect(alert.textContent).toContain("was answered with a redirect");
      expect(servers.first).toEqual(["POST /api/v2/plans/2/drafts/9/apply"]);
      expect(servers.destination).toEqual([]);
      expect(writes(fetchMock)).toHaveLength(1);

      redirectAccept = false;
      fireEvent.click(within(gate).getByRole("button", { name: /^Accept$/ }));
      await screen.findByText(/Accepted\. The Plan is now version/);
      const sent = writes(fetchMock);
      expect(sent).toHaveLength(2);
      expect(sent[1]!.key).toBe(sent[0]!.key);
    },
  );

  it("previewDraftAccept refuses a 307 redirect and blocks Accept", async () => {
    servers.redirectWith(307);
    const fetchMock = vi.fn((path: string, init?: RequestInit) => {
      if (path === "/api/v2/plans/2/drafts/9/accept-preview") {
        return servers.forward(path, init);
      }
      return core()(path, init);
    }) as unknown as ReturnType<typeof core>;
    renderAt(fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    const alert = await within(gate).findByRole("alert");
    expect(alert.textContent).toContain("was answered with a redirect");
    expect(within(gate).getByRole("button", { name: /^Accept$/ }).getAttribute("aria-disabled")).toBe(
      "true",
    );
    expect(servers.first).toEqual(["GET /api/v2/plans/2/drafts/9/accept-preview"]);
    expect(servers.destination).toEqual([]);
  });
});
