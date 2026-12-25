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
import { endRequests } from "../core/client";
import { build } from "../core/overview.test-utils";
import { redirectServers } from "../core/redirectServers.test-utils";
import { clickAt, newPlace } from "../frame/clickAt.test-utils";
import { OFFLINE_REASON } from "../frame/connection";
import { typeOnPage } from "../frame/typedText.test-utils";
import { routes } from "../routes";
import { ACCEPT_ANSWER_MS, planQuery, REFRESH_ANSWER_MS } from "./BuildPlan";
import { DRAFT_OPEN, NO_DRAFT, PLATES_CLEARED } from "./planCopy";
import { renameBuild } from "./renameBuild";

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
      {
        draft_part_id: 12,
        filename: "gear.stl",
        field: "quantity_effective",
        old: { kind: "integer", value: 2 },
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

const renderAt = (fetchImpl: ReturnType<typeof core>) => renderRouted(fetchImpl).queryClient;

function renderRouted(fetchImpl: ReturnType<typeof core>) {
  vi.stubGlobal("fetch", fetchImpl);
  const router = createMemoryRouter(routes, { initialEntries: ["/builds/2/plan"] });
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({
    queries: { ...queryClient.getDefaultOptions().queries, retryDelay: 0 },
    mutations: { ...queryClient.getDefaultOptions().mutations, retryDelay: 0 },
  });
  render(<App router={router} queryClient={queryClient} />);
  return { router, queryClient };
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
    let successorOpen = true;
    let originalHeaderVersion = 1;
    let ended = false;
    const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
      if (ended && path !== "/health") return problem(401, "unauthenticated");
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
      if (path === draftsPath && madeSuccessor && successorOpen) {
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
      endSession: () => {
        ended = true;
      },
      closeSuccessor: () => {
        successorOpen = false;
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

  it("shows the draft that took the refreshed one's place, as after a restore", async () => {
    const { client, closeSuccessor } = setup(() => undefined);
    await staleSave();
    click("Refresh from Sources");
    await screen.findByRole("textbox", { name: /Quantity of renamed-bracket/ });
    closeSuccessor();
    await act(() => client.refetchQueries({ queryKey: ["core", "plan", 2] }));
    expect(await screen.findByRole("textbox", { name: /Quantity of bracket/ })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Review and accept" })).toBeTruthy();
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

  it("does not say that a refresh was refused when the session had ended: it can be done", async () => {
    const { fetchMock } = setup(() =>
      Response.json({ detail: "Authentication required" }, { status: 401 }),
    );
    await staleSave();
    click("Refresh from Sources");
    await screen.findByText(/^The core could not confirm refresh\./);
    // Signing in loads the app afresh, without the request that could be checked.
    expect(
      screen.getByText(/After you sign in, the Plan tab shows the refreshed draft/),
    ).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Check refresh" })).toBeNull();
    expect(screen.queryByText(/^Refresh refused/)).toBeNull();
    expect(screen.getByText(/this change may not be saved/)).toBeTruthy();
    expect(quantity("bracket").value).toBe("7");
    expect(writes(fetchMock)).toHaveLength(2);
  });

  it("keeps the page and sends nothing more when the session ends before that read", async () => {
    const { fetchMock, endSession } = setup(() => problem(409, "header_changed"));
    await staleSave();
    click("Refresh from Sources");
    await screen.findByRole("button", { name: "Check current draft" });
    endSession();
    click("Check current draft");
    await screen.findByText(/Copy any text you have not saved/);
    expect(quantity("bracket").value).toBe("7");
    expect(screen.queryByRole("button", { name: "Sign out" })).toBeNull();
    const sent = fetchMock.mock.calls.filter(([path]) => path !== "/health").length;
    expect(screen.queryByRole("button", { name: "Check current draft" })).toBeNull();
    await act(() => new Promise((settled) => setTimeout(settled, 30)));
    expect(fetchMock.mock.calls.filter(([path]) => path !== "/health")).toHaveLength(sent);
  });

  it("replays an unconfirmed write only on request, then retries only the successor reads", async () => {
    let sends = 0;
    let reads = 0;
    const { fetchMock } = setup(
      () => (sends++ === 0 ? problem(503, "outcome_unknown") : undefined),
      () => (reads++ === 0 ? problem(503, "unavailable") : json(refreshed)),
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

  /** Reads the preview again and shows it: the query tells the screen one timer later. */
  const previewAgain = (client: ReturnType<typeof renderAt>) =>
    act(async () => {
      await client.invalidateQueries({ queryKey: ["core", "accept-preview"] });
      await new Promise((shown) => setTimeout(shown));
    });

  it("keeps the experiment's name and its result when the preview cannot be read again", async () => {
    let down = false;
    const fetchMock = core({
      preview: () => (down ? problem(503, "unavailable") : json(preview(1))),
      write: (path) => (path.endsWith("/duplicate") ? json(COPY, 201) : undefined),
    });
    const queryClient = renderAt(fetchMock);
    const readAgain = () => previewAgain(queryClient);
    const gate = await openGate();
    const name = await within(gate).findByRole<HTMLInputElement>("textbox", {
      name: "Experiment name",
    });
    fireEvent.change(name, { target: { value: "Lighter infill" } });
    down = true;
    await readAgain();
    await within(gate).findByRole("button", { name: "Check again" });
    expect(name.isConnected).toBe(true);
    expect(name.value).toBe("Lighter infill");
    const accept = within(gate).getByRole("button", { name: "Accept" });
    expect(accept.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(
      within(gate).getByRole("button", { name: "Start an experiment from Other kit" }),
    );
    await within(gate).findByText(/^Started Lighter infill/);
    down = false;
    await readAgain();
    await within(gate).findByText(/saves a snapshot/);
    expect(accept.getAttribute("aria-disabled")).toBeNull();
    expect(name.isConnected).toBe(true);
    expect(within(gate).getByRole("link", { name: "Open Lighter infill" })).toBeTruthy();
  });

  /** A gate whose refusal names `held.by`, which a test can change before it reads again. */
  const heldGate = async (held: { by: { name: string; profile_id: number } }) => {
    const fetchMock = core({
      preview: () =>
        json({ code: "duplicate_order", order_number: "PO-7", builds: [held.by] }, 409),
      write: (path) => (path.endsWith("/duplicate") ? problem(503, "unavailable") : undefined),
    });
    const queryClient = renderAt(fetchMock);
    const gate = await openGate();
    const start = await within(gate).findByRole("button", { name: /^Start an experiment from/ });
    return {
      fetchMock,
      gate,
      start,
      name: within(gate).getByRole<HTMLInputElement>("textbox", { name: "Experiment name" }),
      readAgain: () => previewAgain(queryClient),
    };
  };

  it("starts nothing with a Space that went down before the Build was renamed", async () => {
    const held = { by: { name: "Other kit", profile_id: 5 } };
    const { start, name, readAgain } = await heldGate(held);
    const letGo = () => fireEvent.keyUp(start, { key: " ", code: "Space" });
    fireEvent.keyDown(start, { key: " ", code: "Space" });
    await readAgain();
    // Letting go presses the button unless that is refused.
    expect(letGo()).toBe(true);
    fireEvent.keyDown(start, { key: " ", code: "Space" });
    held.by = { name: "Renamed kit", profile_id: 5 };
    await readAgain();
    expect(start.textContent).toBe("Start an experiment from Renamed kit");
    expect(letGo()).toBe(false);
    // A name nobody typed or sent follows the Build.
    expect(name.value).toBe("Renamed kit experiment");
  });

  it("leaves Start when another Build holds the order, and keeps the typed name", async () => {
    const held = { by: { name: "Other kit", profile_id: 5 } };
    const { gate, start, name, readAgain } = await heldGate(held);
    fireEvent.change(name, { target: { value: "Lighter infill" } });
    start.focus();
    await readAgain();
    expect(document.activeElement).toBe(start);
    held.by = { name: "Spare kit", profile_id: 6 };
    await readAgain();
    const next = within(gate).getByRole("button", { name: "Start an experiment from Spare kit" });
    expect(document.activeElement).not.toBe(next);
    expect(start.isConnected).toBe(false);
    expect(name.isConnected).toBe(true);
    expect(name.value).toBe("Lighter infill");
  });

  it("sends the same name again after the Build was renamed", async () => {
    const held = { by: { name: "Other kit", profile_id: 5 } };
    const { fetchMock, gate, start, name, readAgain } = await heldGate(held);
    fireEvent.click(start);
    await within(gate).findByText(/could not confirm the experiment Other kit experiment/);
    held.by = { name: "Renamed kit", profile_id: 5 };
    await readAgain();
    expect(start.textContent).toBe("Start an experiment from Renamed kit");
    expect(name.value).toBe("Other kit experiment");
    fireEvent.click(start);
    await waitFor(() => expect(duplicates(fetchMock)).toHaveLength(2));
    expect(duplicates(fetchMock).map((write) => write.body.name)).toEqual([
      "Other kit experiment",
      "Other kit experiment",
    ]);
  });

  it("scrolls to the focused field only when the preview comes back", async () => {
    const answer = { down: false, version: 1 };
    const fetchMock = core({
      preview: () => (answer.down ? problem(503, "unavailable") : json(preview(answer.version))),
    });
    const queryClient = renderAt(fetchMock);
    const readAgain = () => previewAgain(queryClient);
    const gate = await openGate();
    const name = await within(gate).findByRole("textbox", { name: "Experiment name" });
    name.focus();
    const scroll = vi.fn();
    name.scrollIntoView = scroll;
    answer.version = 2;
    await readAgain();
    expect(scroll).not.toHaveBeenCalled();
    answer.down = true;
    await readAgain();
    await within(gate).findByRole("button", { name: "Check again" });
    expect(scroll).not.toHaveBeenCalled();
    answer.down = false;
    await readAgain();
    await within(gate).findByText(/saves a snapshot/);
    expect(scroll).toHaveBeenCalledTimes(1);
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
    expect(alert.textContent).toBe(
      "A Build named Other kit experiment already exists. If you started this experiment before, look for it in the Builds list. Otherwise choose another name.",
    );
  });

  it("starts one experiment for a double click, and another only under a new name", async () => {
    const fetchMock = core({
      write: (path) => (path.endsWith("/duplicate") ? json(COPY, 201) : undefined),
    });
    renderAt(fetchMock);
    const gate = await openGate();
    const start = await within(gate).findByRole("button", {
      name: "Start an experiment from Other kit",
    });
    fireEvent.click(start);
    await within(gate).findByText(/as an experiment of Other kit/);
    fireEvent.click(start);
    expect(start.getAttribute("aria-disabled")).toBe("true");
    expect(document.getElementById(start.getAttribute("aria-describedby")!)?.textContent).toBe(
      "Change the name to start another experiment.",
    );
    expect(within(gate).getByRole("link", { name: "Open Other kit experiment" })).toBeTruthy();
    const name = within(gate).getByRole("textbox", { name: "Experiment name" });
    fireEvent.change(name, { target: { value: "Second try" } });
    fireEvent.click(start);
    await within(gate).findByRole("link", { name: "Open Second try" });
    expect(duplicates(fetchMock).map(({ body }) => body)).toEqual([
      { name: "Other kit experiment" },
      { name: "Second try" },
    ]);
  });

  it("says to look for the experiment after signing in when the session ended with it", async () => {
    const fetchMock = core({
      write: (path) => (path.endsWith("/duplicate") ? problem(401, "unauthenticated") : undefined),
    });
    renderAt(fetchMock);
    const gate = await openGate();
    typeOnPage();
    fireEvent.click(
      await within(gate).findByRole("button", { name: "Start an experiment from Other kit" }),
    );
    await within(gate).findByText(
      "The core could not confirm the experiment Other kit experiment. After you sign in, look for it in the Builds list before you start it again.",
    );
    expect(duplicates(fetchMock)).toHaveLength(1);
  });

  it("names the experiment after an unknown outcome, and sends it again only on a press", async () => {
    let sends = 0;
    const fetchMock = core({
      write: (path) => {
        if (!path.endsWith("/duplicate")) return undefined;
        sends += 1;
        return sends === 1
          ? json({ type: "about:blank", title: "Internal Server Error", status: 500 }, 500)
          : problem(409, "duplicate_build_name");
      },
    });
    renderAt(fetchMock);
    const gate = await openGate();
    const start = await within(gate).findByRole("button", {
      name: "Start an experiment from Other kit",
    });
    const name = within(gate).getByRole("textbox", { name: "Experiment name" });
    fireEvent.change(name, { target: { value: " First  try " } });
    fireEvent.click(start);
    const alert = await within(gate).findByRole("alert");
    // The text keeps the name it is about when the field holds another. Two spaces look like one
    // in it, so they are sent as one: the core tells such names apart.
    fireEvent.change(name, { target: { value: "first try" } });
    await act(() => new Promise((settled) => setTimeout(settled, 50)));
    expect(alert.textContent).toBe(
      "The core could not confirm the experiment First try. You can start it again: with that same name it cannot make a second one.",
    );
    expect(sends).toBe(1);
    fireEvent.change(name, { target: { value: "First try" } });
    fireEvent.click(start);
    await within(gate).findByText(/^A Build named First try already exists\. If you started/);
    expect(duplicates(fetchMock).map(({ body }) => body)).toEqual([
      { name: "First try" },
      { name: "First try" },
    ]);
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

it("says that the Plan could not refresh when the core does not answer, and Retry reads it again", async () => {
  const fetchMock = core();
  const queryClient = renderAt(fetchMock);
  const start = await screen.findByRole("button", { name: "Review and accept" });
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const answer = fetchMock.getMockImplementation()!;
  const isList = (path: string) => path === "/api/v2/plans/2/drafts";
  fetchMock.mockImplementation((path, init) =>
    isList(path) ? new Promise(() => {}) : answer(path, init),
  );
  act(() => void queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
  await act(() => vi.advanceTimersByTimeAsync(REFRESH_ANSWER_MS - 1_000));
  expect(screen.queryByText(/Could not refresh/)).toBeNull();
  await act(() => vi.advanceTimersByTimeAsync(1_500));
  const alert = screen.getByText(/^Could not refresh Plan\. Showing data from/).closest("div")!;
  expect(alert.textContent).toContain("The core has not answered for 15 seconds.");
  // The draft, with what the user is doing in it, stays.
  expect(start.isConnected).toBe(true);
  fetchMock.mockImplementation(answer);
  const reads = () => fetchMock.mock.calls.filter(([path]) => isList(path)).length;
  const before = reads();
  fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(screen.queryByText(/Could not refresh/)).toBeNull());
  expect(reads()).toBe(before + 1);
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
    await screen.findByText(/this change may not be saved/);
    const links = screen.getAllByRole("link", { name: "sign in" });
    expect(links.map((link) => link.closest("p")?.textContent)).toEqual([
      "You were signed out. Copy any text you have not saved before you sign in. What this page shows may be out of date, so after you sign in, check your last change before you repeat it.",
      "You were signed out, and this change may not be saved. Copy it before you sign in.",
    ]);
    for (const link of links) {
      expect(link.getAttribute("href")).toBe("/login?next=%2Fbuilds%2F2%2Fplan");
    }
    // The next session can be on other data, so an edit made here after it is not sent.
    signedOut = false;
    fireEvent.change(name, { target: { value: "Bracket kit v4" } });
    fireEvent.blur(name);
    await act(() => new Promise((settled) => setTimeout(settled, 30)));
    expect(screen.queryByRole("heading", { name: "Sign in" })).toBeNull();
    expect(field("Name").value).toBe("Bracket kit v4");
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

  it("sends a refused header save again on Enter, even while a Part write runs", async () => {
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
    // A blur sends only what was typed since the last try.
    fireEvent.blur(field("Name"));
    fireEvent.keyDown(field("Name"), { key: "Enter" });
    act(() => held.splice(0).forEach((release) => release()));
    await waitFor(() => expect(puts).toEqual(["Bracket kit v3", "Bracket kit v3"]));
  });

  it("toggles Included from the last click while the first toggle is saving", async () => {
    const held: (() => void)[] = [];
    let included = false;
    const saved = () => ({ ...workspace(), parts: [part(12, "gear.stl", included, 4)] });
    const fetchMock = core({
      draft: saved,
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
                    workspace: saved(),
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
    included = true;
    act(() => held.splice(0).forEach((release) => release()));
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(2));
    included = false;
    act(() => held.splice(0).forEach((release) => release()));
    expect(writes(fetchMock).map((w) => w.body.decisions[0].value)).toEqual([true, false]);
    await screen.findByText(/^Saved to the draft/);
    expect(box.checked).toBe(false);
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
      "Not saved: The draft changed somewhere else. The latest draft is shown; make the change again. Not saved: stl/gear.stl: Include.",
    );
    expect(screen.queryByText(/preview/)).toBeNull();
    await waitFor(() => expect(box.checked).toBe(false));
    fireEvent.change(field("Name"), { target: { value: "Bracket kit v3" } });
    fireEvent.blur(field("Name"));
    await waitFor(() => expect(writes(fetchMock).some((w) => w.method === "PUT")).toBe(true));
    await screen.findByText(/Saving to the draft/);
    expect(box.checked).toBe(false);
  });

  it("still names an older refusal after a later save", async () => {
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
    await screen.findByText("Not saved: Name: Bracket kit v3. Enter again what you still need.");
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
    // The core lists the typed quantity and the one that counts; the gate says it once.
    const quantities = within(gate).getAllByText(/^gear\.stl: Quantity/);
    expect(quantities.map((line) => line.textContent)).toEqual(["gear.stl: Quantity 2 to 4"]);
    expect(within(gate).getByText("gear.stl, unit 1: printed")).toBeTruthy();
    expect(within(gate).getByText("Plate 1 on Voron 2.4 is cleared (3 units)")).toBeTruthy();
    expect(
      within(gate).getByText(
        "The Plan's units change, so Accept clears these Plates. Then use Prepare Plates on Production to lay out the units left to print.",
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

describe("GRE-2549 a Plan field that is not saved when the session ends", () => {
  /** The Plan on a core that can end the session, after which a read finds out. */
  const openPlan = async (write?: Handler, rest: Core = {}) => {
    let ended = false;
    let signedIn = core({ ...rest, write });
    const fetchMock = vi.fn((path: string, init?: RequestInit) =>
      ended && path !== "/health"
        ? Promise.resolve(problem(401, "unauthenticated"))
        : signedIn(path, init),
    );
    const queryClient = renderAt(fetchMock);
    await screen.findByRole("textbox", { name: /^Quantity of bracket\.stl/ });
    const endSession = async () => {
      ended = true;
      await act(() => queryClient.invalidateQueries({ queryKey: ["core"] }));
    };
    /** Another tab signs in and turns Orders off; this page then asks for the Modules again. */
    const ordersOffElsewhere = () => {
      ended = false;
      signedIn = core({ orders: "off" });
      return act(() => queryClient.invalidateQueries({ queryKey: ["core", "modules"] }));
    };
    return { fetchMock, queryClient, endSession, ordersOffElsewhere };
  };
  const quantity = (part: string) =>
    screen.getByRole<HTMLInputElement>("textbox", { name: new RegExp(`^Quantity of ${part}`) });
  const enter = (box: HTMLElement, value: string) => {
    act(() => box.focus());
    fireEvent.change(box, { target: { value } });
    fireEvent.input(box, { target: { value } });
  };

  it("stays while a field is being typed in, also when another with the same text was saved", async () => {
    const { fetchMock, endSession } = await openPlan((path) =>
      path === "/api/v2/plans/2/drafts/save"
        ? json({
            receipt: {
              profile_id: 2,
              draft_id: 9,
              reconciliation_id: 1,
              snapshot_digest: DIGEST,
              saved_at: "2026-11-07T00:00:00.000Z",
            },
            workspace: overridden(5),
          })
        : undefined,
    );
    enter(quantity("bracket"), "5");
    enter(quantity("gear"), "5");
    await screen.findByText(/^Saved to the draft/);
    await endSession();
    expect(quantity("gear").value).toBe("5");
    expect(writes(fetchMock)).toHaveLength(1);
  });

  it("stays when a blank name holds back what was typed in another field", async () => {
    const { fetchMock, endSession } = await openPlan();
    enter(field("Name"), "");
    enter(field("Customer"), "Acme Tools");
    fireEvent.blur(field("Customer"));
    await endSession();
    expect(field("Customer").value).toBe("Acme Tools");
    expect(writes(fetchMock)).toEqual([]);
  });

  it("keeps the Customer on screen when Orders is turned off in the next session", async () => {
    const { endSession, ordersOffElsewhere } = await openPlan();
    enter(field("Customer"), "Acme Tools");
    await endSession();
    await ordersOffElsewhere();
    expect(field("Customer").value).toBe("Acme Tools");
  });

  it("still says that a save may have landed when the user leaves its field after it", async () => {
    const header = "/api/v2/plans/2/drafts/header";
    const { fetchMock } = await openPlan(lostThenRefused(header));
    enter(field("Name"), "Bracket kit v9");
    fireEvent.keyDown(field("Name"), { key: "Enter" });
    await screen.findByText(/^Save not confirmed: /);
    fireEvent.blur(field("Name"));
    await act(() => new Promise((settled) => setTimeout(settled, 30)));
    expect(screen.getByText(/^Save not confirmed: /)).toBeTruthy();
    expect(sentTo(fetchMock, header)).toHaveLength(2);
  });

  it("does not say so of another field, whose own save was refused", async () => {
    const { fetchMock } = await openPlan((path) =>
      path === "/api/v2/plans/2/drafts/header"
        ? Promise.reject(new TypeError("Failed to fetch"))
        : problem(401, "unauthenticated"),
    );
    enter(field("Name"), "Bracket kit v9");
    fireEvent.keyDown(field("Name"), { key: "Enter" });
    await screen.findByText(/^Save not confirmed: /, {}, { timeout: 4000 });
    enter(quantity("bracket"), "5");
    fireEvent.keyDown(quantity("bracket"), { key: "Enter" });
    expect(await screen.findByText(/and this change may not be saved/)).toBeTruthy();
    expect(screen.queryByText(/^Save not confirmed: /)).toBeNull();
    expect(sentTo(fetchMock, "/api/v2/plans/2/drafts/save")).toHaveLength(1);
  });

  it("still says that an Accept may have gone through when the session ends after it", async () => {
    const { fetchMock } = await openPlan(() => {
      endRequests(true);
      return Promise.reject(new TypeError("Failed to fetch"));
    });
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = within(await screen.findByRole("dialog", { name: "Accept this draft" }));
    await gate.findByText(/saves a snapshot/);
    fireEvent.click(gate.getByRole("button", { name: "Accept" }));
    await gate.findByText(/could not confirm whether Accept went through/);
    fireEvent.click(gate.getByRole("button", { name: "Accept" }));
    await act(() => new Promise((settled) => setTimeout(settled, 30)));
    expect(gate.getByText(/could not confirm whether Accept went through/)).toBeTruthy();
    expect(writes(fetchMock)).toHaveLength(1);
  });

  const APPLY = "/api/v2/plans/2/drafts/9/apply";
  const sentTo = (fetchMock: ReturnType<typeof core>, path: string) =>
    writes(fetchMock).filter((sent) => sent.path === path);
  /** Loses the answer to the first try of `path`, and refuses the next ones. */
  const lostThenRefused = (path: string) => {
    let sends = 0;
    return (sent: string) => {
      if (sent !== path) return undefined;
      sends += 1;
      if (sends === 1) return Promise.reject(new TypeError("Failed to fetch"));
      return problem(401, "unauthenticated");
    };
  };

  it("still says that an Accept may have gone through when its own resend is refused", async () => {
    const { fetchMock } = await openPlan(lostThenRefused(APPLY));
    enter(field("Customer"), "Acme Tools");
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = within(await screen.findByRole("dialog", { name: "Accept this draft" }));
    await gate.findByText(/saves a snapshot/);
    fireEvent.click(gate.getByRole("checkbox", { name: "Go on without them" }));
    fireEvent.click(gate.getByRole("button", { name: "Accept" }));
    const { textContent } = await gate.findByText(/could not confirm whether Accept went through/);
    expect(textContent).toContain("After you sign in, look in History before you accept again");
    expect(textContent).not.toContain("will not accept twice");
    expect(sentTo(fetchMock, APPLY)).toHaveLength(2);
  });

  it("still says that a match may have been saved when its resends are refused", async () => {
    const reconcile = "/api/v2/plans/2/drafts/9/reconciliation";
    const { fetchMock } = await openPlan(lostThenRefused(reconcile), {
      draft: () => ({ ...workspace(), reconciliation: { kind: "unresolved", conflicts: [] } }),
      preview: () => problem(409, "reconciliation_required"),
    });
    enter(field("Customer"), "Acme Tools");
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = within(await screen.findByRole("dialog", { name: "Accept this draft" }));
    await gate.findByText(/^Match not confirmed: /);
    fireEvent.click(gate.getByRole("button", { name: /^Match printed units/ }));
    await act(() => new Promise((settled) => setTimeout(settled, 30)));
    expect(gate.getByText(/^Match not confirmed: /)).toBeTruthy();
    expect(sentTo(fetchMock, reconcile)).toHaveLength(2);
  });

  it("does not say that a match was not saved when the session had ended: it can be", async () => {
    const reconcile = "/api/v2/plans/2/drafts/9/reconciliation";
    const { fetchMock } = await openPlan(
      (path) => (path === reconcile ? problem(401, "unauthenticated") : undefined),
      {
        draft: () => ({ ...workspace(), reconciliation: { kind: "unresolved", conflicts: [] } }),
        preview: () => problem(409, "reconciliation_required"),
      },
    );
    enter(field("Customer"), "Acme Tools");
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = within(await screen.findByRole("dialog", { name: "Accept this draft" }));
    const { textContent } = await gate.findByText(/^Match not confirmed: /);
    expect(textContent).toContain("After you sign in, open Accept again");
    expect(textContent).not.toContain("will not match twice");
    expect(sentTo(fetchMock, reconcile)).toHaveLength(1);
  });

  it("stays on another page, and names an edit that only this page still has", async () => {
    const { fetchMock, endSession } = await openPlan();
    enter(field("Name"), "");
    enter(field("Customer"), "Acme Tools");
    fireEvent.blur(field("Customer"));
    fireEvent.click(screen.getByRole("link", { name: "Library" }));
    await screen.findByRole("heading", { name: "Library" });
    await endSession();
    const said = (await screen.findByText(/^You were signed out\./)).closest("[role=alert]")!;
    expect(
      within(said as HTMLElement)
        .getAllByRole("listitem")
        .map((li) => li.textContent),
    ).toEqual(["Name: (blank)", "Customer: Acme Tools"]);
    expect(writes(fetchMock)).toEqual([]);
  });

  /** The lists of unsaved edits, each with the Build it names. */
  const listedEdits = (container: Element) =>
    [...container.querySelectorAll("ul")].map((list) => ({
      build: /^These edits to the Plan of (.+) were not saved/.exec(
        list.previousElementSibling!.textContent!,
      )?.[1],
      edits: [...list.children].map((li) => li.textContent),
    }));
  const kept = async () =>
    listedEdits((await screen.findByText(/^You were signed out\./)).closest("[role=alert]")!);
  const openLibrary = async () => {
    fireEvent.click(screen.getByRole("link", { name: "Library" }));
    await screen.findByRole("heading", { name: "Library" });
  };

  it("names the Build of each unsaved edit, also when two Builds have the same one", async () => {
    let ended = false;
    const two = core();
    const other = core();
    const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
      if (ended) return problem(401, "unauthenticated");
      if (!path.includes("/plans/3")) return two(path, init);
      const answer = await other(path.replace("/plans/3", "/plans/2"), init);
      const text = (await answer.text())
        .replaceAll('"profile_id":2', '"profile_id":3')
        .replaceAll('"name":"Bracket kit"', '"name":"Spool rack"');
      return new Response(text, { status: answer.status, headers: answer.headers });
    });
    const { router, queryClient } = renderRouted(fetchMock as unknown as typeof two);
    for (const id of [2, 3]) {
      await act(() => router.navigate(`/builds/${id}/plan`));
      await screen.findByRole("textbox", { name: /^Quantity of bracket\.stl/ });
      enter(field("Name"), "");
      enter(field("Customer"), "Acme Tools");
      fireEvent.blur(field("Customer"));
      await openLibrary();
    }
    const edits = ["Name: (blank)", "Customer: Acme Tools"];
    const both = [
      { build: "Bracket kit", edits },
      { build: "Spool rack", edits },
    ];
    fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
    const question = screen.getByRole("dialog", { name: "Sign out?" });
    expect(listedEdits(question)).toEqual(both);
    fireEvent.click(within(question).getByRole("button", { name: "Cancel" }));
    expect(writes(fetchMock)).toEqual([]);
    ended = true;
    await act(() => queryClient.invalidateQueries({ queryKey: ["core"] }));
    expect(await kept()).toEqual(both);
  });

  it.each([
    ["", () => {}],
    // As after five minutes.
    [
      ", also once no read of it is kept",
      (client: QueryClient) => client.removeQueries({ type: "inactive" }),
    ],
  ])("names a Build as it was last renamed%s", async (_, later) => {
    const { endSession, queryClient } = await openPlan((path) =>
      path === "/api/v2/plans/2" ? json({ ...build, name: "Spool rack" }) : undefined,
    );
    enter(field("Name"), "");
    enter(field("Customer"), "Acme Tools");
    fireEvent.blur(field("Customer"));
    await openLibrary();
    // Builds, where the rename is made, has its list.
    queryClient.setQueryData(["core", "builds"], { profiles: [build] });
    await act(async () => void (await renameBuild(queryClient, 2, "Spool rack")));
    later(queryClient);
    await endSession();
    expect((await kept()).map(({ build }) => build)).toEqual(["Spool rack"]);
  });

  it("does not list a value set back to the saved one, though a blank name held it back", async () => {
    const { endSession } = await openPlan();
    const saved = field("Customer").value;
    enter(field("Name"), "");
    enter(field("Customer"), "Acme Tools");
    fireEvent.blur(field("Customer"));
    enter(field("Customer"), saved);
    fireEvent.blur(field("Customer"));
    await openLibrary();
    await endSession();
    expect(await kept()).toEqual([{ build: "Bracket kit", edits: ["Name: (blank)"] }]);
  });

  it.each([
    ["the value from before, which the Plan no longer holds", "Acme", ["Customer: Acme"]],
    ["the value that another window saved", "Beta", []],
  ])("compares %s with the Plan as last read", async (_, last, listed) => {
    let customer = "Acme";
    let ended = false;
    const rest = core();
    const fetchMock = vi.fn((path: string, init?: RequestInit) => {
      if (ended) return Promise.resolve(problem(401, "unauthenticated"));
      if (path !== "/api/v2/plans/2/drafts/9/header") return rest(path, init);
      const view = draftHeader(customer === "Acme" ? 1 : 2);
      return Promise.resolve(
        json({ ...view, draft: { ...view.draft!, header: { ...view.draft!.header, customer } } }),
      );
    });
    const queryClient = renderAt(fetchMock);
    await screen.findByRole("textbox", { name: /^Quantity of bracket\.stl/ });
    enter(field("Name"), "");
    enter(field("Customer"), "Acme Tools");
    fireEvent.blur(field("Customer"));
    customer = "Beta";
    await act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
    enter(field("Customer"), last);
    fireEvent.blur(field("Customer"));
    await openLibrary();
    ended = true;
    await act(() => queryClient.invalidateQueries({ queryKey: ["core"] }));
    expect(await kept()).toEqual([{ build: "Bracket kit", edits: ["Name: (blank)", ...listed] }]);
  });

  const HEADER = "/api/v2/plans/2/drafts/header";
  /** A Plan whose next header save waits for `land`, sent with a new Customer. */
  const openWithSave = async () => {
    let land = () => {};
    const app = await openPlan((path, init) => {
      if (path !== HEADER) return undefined;
      const { header } = JSON.parse(String(init!.body));
      const draft = { header, header_version: 2, updated_at: "2026-11-07T00:00:00.000Z" };
      return new Promise<Response>((done) => {
        land = () =>
          done(
            json({
              receipt: { profile_id: 2, draft_id: 9, header: draft },
              header: { ...draftHeader(2), draft },
            }),
          );
      });
    });
    enter(field("Customer"), "Acme Tools");
    fireEvent.blur(field("Customer"));
    await waitFor(() => expect(sentTo(app.fetchMock, HEADER)).toHaveLength(1));
    return { ...app, land: () => act(async () => land()) };
  };

  it("updates the sign-out question when a pending save lands after retyping its value", async () => {
    const { land, fetchMock } = await openWithSave();
    enter(field("Customer"), "Acme Tools!");
    enter(field("Customer"), "Acme Tools");
    fireEvent.blur(field("Customer"));
    fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
    expect(fetchMock.mock.calls.map(([path]) => path)).not.toContain("/auth/logout");
    const dialog = screen.getByRole("dialog", { name: "Sign out?" });
    expect(listedEdits(dialog)).toEqual([{ build: "Bracket kit", edits: ["Customer: Acme Tools"] }]);
    await land();
    await within(dialog).findByText("Every edit is saved now.");
    expect(listedEdits(dialog)).toEqual([]);
  });

  it("keeps a retyped quantity in the sign-out question if its save fails", async () => {
    const { promise, resolve } = Promise.withResolvers<Response>();
    const { fetchMock } = await openPlan(() => promise);
    const box = quantity("bracket");
    enter(box, "7");
    fireEvent.blur(box);
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
    enter(box, "78");
    enter(box, "7");
    fireEvent.blur(box);
    fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
    const dialog = screen.getByRole("dialog", { name: "Sign out?" });
    const expected = [{ build: "Bracket kit", edits: ["stl/bracket.stl quantity: 7"] }];
    expect(listedEdits(dialog)).toEqual(expected);
    resolve(problem(409, "draft_changed"));
    await screen.findByText(/^Not saved: The draft changed/);
    expect(listedEdits(dialog)).toEqual(expected);
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(quantity("bracket").value).toBe("7");
    expect(writes(fetchMock)).toHaveLength(1);
  });

  it("no longer lists an edit once its save lands after all", async () => {
    const { endSession, land } = await openWithSave();
    await openLibrary();
    await endSession();
    expect(await kept()).toEqual([{ build: "Bracket kit", edits: ["Customer: Acme Tools"] }]);
    await land();
    await waitFor(async () => expect(await kept()).toEqual([]));
  });

  it("lists a value set back to the saved one while a save of another can still land", async () => {
    const { endSession } = await openWithSave();
    enter(field("Customer"), "Acme");
    await openLibrary();
    await endSession();
    expect(await kept()).toEqual([{ build: "Bracket kit", edits: ["Customer: Acme"] }]);
  });

  it("does not list what a field on screen holds", async () => {
    const { endSession } = await openPlan();
    enter(field("Customer"), "Acme Tools");
    await endSession();
    const said = screen.getByText(/^You were signed out\./).closest("[role=alert]")!;
    expect(within(said as HTMLElement).queryByRole("listitem")).toBeNull();
  });

  it("opens sign-in from another page when no edit is left", async () => {
    const { endSession } = await openPlan();
    const saved = field("Customer").value;
    enter(field("Customer"), "Acme Tools");
    enter(field("Customer"), saved);
    fireEvent.blur(field("Customer"));
    fireEvent.click(screen.getByRole("link", { name: "Library" }));
    await screen.findByRole("heading", { name: "Library" });
    await endSession();
    await waitFor(() => expect(screen.queryByRole("heading", { name: "Library" })).toBeNull());
    expect(screen.queryByText(/^You were signed out\./)).toBeNull();
  });

  it("does not ask to check again in an Accept gate that can no longer read", async () => {
    const { endSession } = await openPlan();
    enter(field("Customer"), "Acme Tools");
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    const gate = within(await screen.findByRole("dialog", { name: "Accept this draft" }));
    await gate.findByText(/saves a snapshot/);
    await endSession();
    const accept = gate.getByRole("button", { name: "Accept" });
    const why = document.getElementById(accept.getAttribute("aria-describedby")!);
    expect(why!.textContent).toBe("You were signed out.");
  });

  it("stays on another tab of the Build, which keeps the Plan's fields", async () => {
    const { endSession } = await openPlan(() => problem(409, "header_changed"));
    enter(field("Name"), "Bracket kit v9");
    fireEvent.blur(field("Name"));
    await screen.findByText(/^Not saved: /);
    fireEvent.click(screen.getByRole("link", { name: "History" }));
    await waitFor(() => expect(screen.queryByRole("textbox", { name: "Name" })).toBeNull());
    await endSession();
    expect(await kept()).toEqual([{ build: "Bracket kit", edits: ["Name: Bracket kit v9"] }]);
    fireEvent.click(screen.getByRole("link", { name: "Plan" }));
    expect((await screen.findByRole<HTMLInputElement>("textbox", { name: "Name" })).value).toBe(
      "Bracket kit v9",
    );
    // The field shows it now.
    expect(await kept()).toEqual([]);
  });
});

describe("GRE-2505 Accept belongs to the draft and the gate it was pressed in", () => {
  const APPLY = "/api/v2/plans/2/drafts/9/apply";
  const RECONCILE = "/api/v2/plans/2/drafts/9/reconciliation";
  const settled = () => act(() => new Promise((done) => setTimeout(done, 50)));
  const lost = () => new TypeError("Failed to fetch");
  /** A core that holds each answer to `path` until the test gives it. */
  const holding = (path: string, rest: Core = {}) => {
    const held: { land: (a: Response) => void; lose: () => void; isGivenUp: () => boolean }[] = [];
    const fetchMock = core({
      ...rest,
      write: (sent, init) =>
        sent === path
          ? new Promise<Response>((land, reject) => {
              const abort = () => reject(new DOMException("Aborted", "AbortError"));
              // As in a browser, a request that was given up never goes out.
              const signal = init?.signal;
              if (signal?.aborted) return abort();
              signal?.addEventListener("abort", abort);
              const isGivenUp = () => signal?.aborted ?? false;
              held.push({ land, lose: () => reject(lost()), isGivenUp });
            })
          : undefined,
    });
    return { fetchMock, held };
  };
  const openGate = async () => {
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    return screen.findByRole("dialog", { name: "Accept this draft" });
  };
  const pressAccept = async (gate: HTMLElement) => {
    const accept = within(gate).getByRole("button", { name: "Accept" });
    await waitFor(() => expect(accept.getAttribute("aria-disabled")).toBeNull());
    fireEvent.click(accept);
  };
  const leaving: [string, (gate: HTMLElement) => void][] = [
    ["Cancel", (gate) => fireEvent.click(within(gate).getByRole("button", { name: "Cancel" }))],
    ["leaving the Build", () => fireEvent.click(document.querySelector('a[href="/builds"]')!)],
  ];

  it.each(leaving)("sends no second Accept after %s", async (_, leave) => {
    const { fetchMock, held } = holding(APPLY);
    renderAt(fetchMock);
    const gate = await openGate();
    await pressAccept(gate);
    await waitFor(() => expect(held).toHaveLength(1));
    leave(gate);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    held[0]!.lose();
    await settled();
    expect(writes(fetchMock)).toHaveLength(1);
  });

  it("still shows an Accept that lands after Cancel", async () => {
    const { fetchMock, held } = holding(APPLY);
    renderAt(fetchMock);
    const gate = await openGate();
    await pressAccept(gate);
    await waitFor(() => expect(held).toHaveLength(1));
    leaving[0]![1](gate);
    held[0]!.land(json(RECEIPT));
    expect(await screen.findByText(/Accepted\. The Plan is now version/)).toBeTruthy();
  });

  it.each(leaving)("sends no second match after %s", async (_, leave) => {
    const { fetchMock, held } = holding(RECONCILE, {
      draft: () => ({ ...workspace(), reconciliation: { kind: "unresolved", conflicts: [] } }),
      preview: () => problem(409, "reconciliation_required"),
    });
    renderAt(fetchMock);
    const gate = await openGate();
    await waitFor(() => expect(held).toHaveLength(1));
    leave(gate);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    held[0]!.lose();
    await settled();
    expect(writes(fetchMock)).toHaveLength(1);
  });

  /** The Plan, whose draft 9 another window can replace with draft 17. */
  const replaceable = (preview17: () => Response) => {
    const other = { ...DRAFT, draft_id: 17, snapshot_digest: "b".repeat(64) };
    const { fetchMock, held } = holding(APPLY);
    let replaced = false;
    const both = vi.fn((path: string, init?: RequestInit) => {
      if (!replaced) return fetchMock(path, init);
      if (path === "/api/v2/plans/2/drafts") {
        return Promise.resolve(json({ profile_id: 2, drafts: [other] }));
      }
      if (path.endsWith("/17")) return Promise.resolve(json(workspace(other)));
      if (path.endsWith("/17/header")) {
        return Promise.resolve(json({ ...draftHeader(1), draft_id: 17 }));
      }
      if (path.endsWith("/17/accept-preview")) return Promise.resolve(preview17());
      return fetchMock(path, init);
    });
    const queryClient = renderAt(both);
    const replace = () => {
      replaced = true;
      return act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
    };
    return { fetchMock: both, held, replace };
  };

  it("keeps to its draft when another one replaces it", async () => {
    const { fetchMock, held, replace } = replaceable(() => problem(409, "reconciliation_required"));
    const gate = await openGate();
    await pressAccept(gate);
    await waitFor(() => expect(held).toHaveLength(1));
    await replace();
    await within(gate).findByText(/^This draft is no longer open/);
    for (let send = 0; send < 3; send += 1) {
      await waitFor(() => expect(held).toHaveLength(send + 1));
      held[send]!.lose();
    }
    await within(gate).findByText(
      "The core could not confirm whether Accept went through. History lists every accepted revision.",
    );
    const sent = writes(fetchMock);
    expect(sent).toHaveLength(3);
    for (const again of sent) expect(again).toEqual(sent[0]);
    expect(sent[0]!.body.expected_snapshot_digest).toBe(DIGEST);
    const accept = within(gate).getByRole("button", { name: "Accept" });
    expect(document.getElementById(accept.getAttribute("aria-describedby")!)?.textContent).toBe(
      "This draft is no longer open.",
    );
    fireEvent.click(within(gate).getByRole("button", { name: "Cancel" }));
    // Opened again, the gate is for the new draft.
    expect(within(await openGate()).queryByText(/no longer open/)).toBeNull();
  });

  it("does not close the gate of another draft when an earlier Accept lands", async () => {
    const { held, replace } = replaceable(() => json(preview(1)));
    const first = await openGate();
    await pressAccept(first);
    await waitFor(() => expect(held).toHaveLength(1));
    leaving[0]![1](first);
    await replace();
    const second = await openGate();
    held[0]!.land(json(RECEIPT));
    expect(await screen.findByText(/Accepted\. The Plan is now version/)).toBeTruthy();
    expect(second.isConnected).toBe(true);
  });

  /** Presses Accept, loses its first answer after 55 seconds, and stops just after a minute. */
  const acceptForAMinute = async () => {
    const { fetchMock, held } = holding(APPLY);
    renderAt(fetchMock);
    const gate = await openGate();
    await within(gate).findByText(/saves a snapshot/);
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    fireEvent.click(within(gate).getByRole("button", { name: "Accept" }));
    await act(() => vi.advanceTimersByTimeAsync(ACCEPT_ANSWER_MS - 5_000));
    held[0]!.lose();
    await act(() => vi.advanceTimersByTimeAsync(4_000));
    expect(held).toHaveLength(2);
    expect(within(gate).queryByRole("alert")).toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(2_000));
    return { gate, held, fetchMock };
  };

  it.each([
    ["with the gate still open", () => {}],
    ["after Cancel", leaving[0]![1]],
  ])("says it cannot tell after a minute, and takes a later answer %s", async (_, then) => {
    const { gate, held } = await acceptForAMinute();
    expect(within(gate).getByRole("alert").textContent).toBe(
      "The core has not answered yet, so it is not known whether Accept went through. Press Accept again to check, or wait for the answer; it will not accept twice. History lists every accepted revision.",
    );
    then(gate);
    held[1]!.land(json(RECEIPT));
    await act(() => vi.advanceTimersByTimeAsync(10));
    vi.useRealTimers();
    expect(await screen.findByText(/Accepted\. The Plan is now version/)).toBeTruthy();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("sends the same request again when a minute passes without an answer", async () => {
    const { gate, held, fetchMock } = await acceptForAMinute();
    const accept = within(gate).getByRole("button", { name: "Accept" });
    expect(accept.getAttribute("aria-disabled")).toBeNull();
    fireEvent.click(accept);
    fireEvent.click(accept);
    await act(() => vi.advanceTimersByTimeAsync(10));
    expect(held).toHaveLength(3);
    const sent = writes(fetchMock);
    expect(sent[2]).toEqual(sent[0]);
    // The new request has its own minute.
    expect(accept.getAttribute("aria-disabled")).toBe("true");
    expect(within(gate).queryByRole("alert")).toBeNull();
    held[2]!.land(json(RECEIPT));
    await act(() => vi.advanceTimersByTimeAsync(10));
    vi.useRealTimers();
    expect(await screen.findByText(/Accepted\. The Plan is now version/)).toBeTruthy();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("gives up the first request once the same one is sent again, so a refusal is final", async () => {
    const { gate, held, fetchMock } = await acceptForAMinute();
    fireEvent.click(within(gate).getByRole("button", { name: "Accept" }));
    await act(() => vi.advanceTimersByTimeAsync(10));
    expect(held).toHaveLength(3);
    // The first two are one Accept and its retry.
    expect(held.map(({ isGivenUp }) => isGivenUp())).toEqual([true, true, false]);
    held[2]!.land(problem(409, "execution_conflict"));
    await act(() => vi.advanceTimersByTimeAsync(ACCEPT_ANSWER_MS));
    vi.useRealTimers();
    expect(held).toHaveLength(3);
    expect(
      within(gate)
        .getAllByRole("alert")
        .map((alert) => alert.textContent),
    ).not.toContainEqual(expect.stringMatching(/not known|could not confirm/));
    await pressAccept(gate);
    await waitFor(() => expect(held).toHaveLength(4));
    const sent = writes(fetchMock).filter(({ path }) => path === APPLY);
    expect(sent.at(-1)!.key).not.toBe(sent[0]!.key);
  });

  it("does not ask for Accept again while the preview has failed", async () => {
    let isDown = false;
    const { held, gate: before } = await reopened(leaving[0]![1], {
      preview: () => (isDown ? problem(503, "outcome_unknown") : json(preview(1))),
    });
    held[0]!.lose();
    await within(before).findByText(/Press Accept again to check/);
    leaving[0]![1](before);
    isDown = true;
    const gate = await openGate();
    await within(gate).findByRole("button", { name: "Check again" });
    const unknown = await within(gate).findByText(/could not confirm whether Accept went through/);
    expect(unknown.textContent).not.toMatch(/Press Accept again/);
    expect(whyNoAccept(gate)).toBe("The preview failed. Check again before you accept.");
    isDown = false;
    fireEvent.click(within(gate).getByRole("button", { name: "Check again" }));
    await within(gate).findByText(/Press Accept again to check/);
    expect(
      within(gate).getByRole("button", { name: "Accept" }).getAttribute("aria-disabled"),
    ).toBeNull();
  });

  it("does not ask for Accept again while an edit is not saved", async () => {
    const { fetchMock, held } = holding(APPLY);
    renderAt(fetchMock);
    const first = await openGate();
    await pressAccept(first);
    await waitFor(() => expect(held).toHaveLength(1));
    leaving[0]![1](first);
    // A Build needs a name, so this stays unsaved.
    fireEvent.change(field("Name"), { target: { value: "" } });
    fireEvent.blur(field("Name"));
    const gate = await openGate();
    held[0]!.lose();
    const unknown = await within(gate).findByText(/could not confirm whether Accept went through/);
    expect(unknown.textContent).not.toMatch(/Press Accept again/);
    expect(whyNoAccept(gate)).toBe("Save the edits named above, or go on without them.");
    fireEvent.click(within(gate).getByRole("checkbox", { name: "Go on without them" }));
    await within(gate).findByText(/Press Accept again to check/);
    expect(writes(fetchMock)).toHaveLength(1);
  });

  it("counts the minute from the press, also in a gate that is opened again", async () => {
    const { fetchMock, held } = holding(APPLY);
    renderAt(fetchMock);
    const first = await openGate();
    await within(first).findByText(/saves a snapshot/);
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    fireEvent.click(within(first).getByRole("button", { name: "Accept" }));
    await act(() => vi.advanceTimersByTimeAsync(ACCEPT_ANSWER_MS - 10_000));
    leaving[0]![1](first);
    await act(() => vi.advanceTimersByTimeAsync(1_000));
    fireEvent.click(screen.getByRole("button", { name: "Review and accept" }));
    await act(() => vi.advanceTimersByTimeAsync(4_000));
    const gate = screen.getByRole("dialog", { name: "Accept this draft" });
    expect(within(gate).queryByRole("alert")).toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(6_000));
    expect(within(gate).getByRole("alert").textContent).toMatch(/has not answered yet/);
    fireEvent.click(within(gate).getByRole("button", { name: "Accept" }));
    await act(() => vi.advanceTimersByTimeAsync(10));
    vi.useRealTimers();
    expect(held).toHaveLength(2);
    const sent = writes(fetchMock);
    expect(sent[1]).toEqual(sent[0]);
  });

  it("after a lost answer sends what was accepted, not a preview that is newer", async () => {
    let version = 1;
    const { fetchMock, held } = holding(APPLY, { preview: () => json(preview(version)) });
    const queryClient = renderAt(fetchMock);
    const gate = await openGate();
    await pressAccept(gate);
    for (let send = 0; send < 3; send += 1) {
      await waitFor(() => expect(held).toHaveLength(send + 1));
      held[send]!.lose();
    }
    await within(gate).findByText(/could not confirm whether Accept went through/);
    // Another window edits the draft, and a reconnect reads the preview again.
    version = 2;
    await act(() => queryClient.invalidateQueries({ queryKey: ["core", "accept-preview"] }));
    await pressAccept(gate);
    await waitFor(() => expect(held).toHaveLength(4));
    const sent = writes(fetchMock);
    expect(sent[3]).toEqual(sent[0]);
    // The core refuses it, so the next Accept is for what the gate shows now.
    held[3]!.land(problem(409, "draft_changed"));
    await within(gate).findByText(/draft changed/i);
    await pressAccept(gate);
    await waitFor(() => expect(held).toHaveLength(5));
    const last = writes(fetchMock)[4]!;
    expect(last.body.expected_header_version).toBe(2);
    expect(last.key).not.toBe(sent[0]!.key);
  });

  /** Presses Accept, closes the gate by `leave` and opens it again. */
  const reopened = async (leave: (typeof leaving)[number][1], rest: Core = {}) => {
    const { fetchMock, held } = holding(APPLY, rest);
    const { router } = renderRouted(fetchMock);
    const first = await openGate();
    await pressAccept(first);
    await waitFor(() => expect(held).toHaveLength(1));
    leave(first);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    await act(() => router.navigate("/builds/2/plan"));
    const gate = await openGate();
    await within(gate).findByText(/saves a snapshot/);
    return { fetchMock, held, gate };
  };
  const whyNoAccept = (gate: HTMLElement) => {
    const accept = within(gate).getByRole("button", { name: "Accept" });
    fireEvent.click(accept);
    return document.getElementById(accept.getAttribute("aria-describedby")!)?.textContent;
  };

  describe.each(leaving)("a gate opened again after %s (GRE-2562)", (_, leave) => {
    it("waits for the earlier Accept, and takes its receipt", async () => {
      const { fetchMock, held, gate } = await reopened(leave);
      expect(whyNoAccept(gate)).toBe("The Accept you pressed before has no answer yet.");
      await settled();
      expect(writes(fetchMock)).toHaveLength(1);
      held[0]!.land(json(RECEIPT));
      await settled();
      if (gate.isConnected) expect(whyNoAccept(gate)).toBe("This draft is no longer open.");
      else expect(screen.getByText(/Accepted\. The Plan is now version/)).toBeTruthy();
      expect(writes(fetchMock)).toHaveLength(1);
    });

    it("sends the same request when the earlier answer was lost", async () => {
      const { fetchMock, held, gate } = await reopened(leave);
      held[0]!.lose();
      await within(gate).findByText(/could not confirm whether Accept went through/);
      expect(writes(fetchMock)).toHaveLength(1);
      await pressAccept(gate);
      await waitFor(() => expect(held).toHaveLength(2));
      const [first, again] = writes(fetchMock);
      expect(again).toEqual(first);
      held[1]!.land(json(RECEIPT));
      expect(await screen.findByText(/Accepted\. The Plan is now version/)).toBeTruthy();
    });

    it("says that the draft is accepted when the core knows it and the answer was lost", async () => {
      let isUsed = false;
      const { fetchMock, held, gate } = await reopened(leave, {
        preview: () => (isUsed ? problem(409, "already_applied") : json(preview(1))),
      });
      held[0]!.lose();
      await within(gate).findByText(/could not confirm whether Accept went through/);
      leaving[0]![1](gate);
      isUsed = true;
      const reads = () =>
        fetchMock.mock.calls.filter(([url]) => /\/plans\/2\/drafts$/.test(String(url))).length;
      const before = reads();
      const next = await openGate();
      await within(next).findByText(/^This draft was accepted\./);
      expect(within(next).getAllByRole("alert")).toHaveLength(1);
      expect(within(next).queryByRole("button", { name: "Check again" })).toBeNull();
      expect(whyNoAccept(next)).toBe("This draft is no longer open.");
      await waitFor(() => expect(reads()).toBeGreaterThan(before));
      expect(writes(fetchMock)).toHaveLength(1);
    });

    it("says why the earlier Accept was refused, and sends the next one as a new request", async () => {
      let version = 1;
      const { fetchMock, held, gate } = await reopened(leave, {
        preview: () => json(preview(version)),
      });
      version = 2;
      held[0]!.land(problem(409, "draft_changed"));
      await within(gate).findByText(/draft changed/i);
      await pressAccept(gate);
      await waitFor(() => expect(held).toHaveLength(2));
      const [first, second] = writes(fetchMock);
      expect(second!.key).not.toBe(first!.key);
      expect(second!.body.expected_header_version).toBe(2);
      held[1]!.land(problem(409, "draft_changed"));
      await within(gate).findByText(/draft changed/i);
      // That refusal is not about a gate that opens later.
      leaving[0]![1](gate);
      const next = await openGate();
      await within(next).findByText(/saves a snapshot/);
      expect(within(next).queryByRole("alert")).toBeNull();
    });
  });

  it("sends an Accept at once while the browser reports no network, and never later", async () => {
    const { fetchMock, held } = holding(APPLY);
    renderAt(fetchMock);
    const gate = await openGate();
    await within(gate).findByText(/saves a snapshot/);
    onlineManager.setOnline(false);
    try {
      await pressAccept(gate);
      await waitFor(() => expect(held).toHaveLength(1));
      held[0]!.land(problem(409, "draft_changed"));
      await within(gate).findByText(/draft changed/i);
    } finally {
      act(() => onlineManager.setOnline(true));
    }
    await settled();
    expect(writes(fetchMock)).toHaveLength(1);
  });

  it("keeps the request of a lost answer whose own retry waited until it was cancelled", async () => {
    const { fetchMock, held } = holding(APPLY);
    const client = renderAt(fetchMock);
    const { mutations } = client.getDefaultOptions();
    client.setDefaultOptions({ mutations: { ...mutations, retryDelay: 100 } });
    const first = await openGate();
    await pressAccept(first);
    await waitFor(() => expect(held).toHaveLength(1));
    held[0]!.lose();
    await settled();
    leaving[0]![1](first);
    await act(() => new Promise((done) => setTimeout(done, 150)));
    expect(held).toHaveLength(1);
    const gate = await openGate();
    await within(gate).findByText(/could not confirm whether Accept went through/);
    await pressAccept(gate);
    await waitFor(() => expect(held).toHaveLength(2));
    const [sent, again] = writes(fetchMock);
    expect(again).toEqual(sent);
  });

  it("sends no Accept once a hidden window is back that the core did not get before (GRE-2544)", async () => {
    const { fetchMock, held } = holding(APPLY);
    renderAt(fetchMock);
    const gate = await openGate();
    await pressAccept(gate);
    await waitFor(() => expect(held).toHaveLength(1));
    focusManager.setFocused(false);
    try {
      for (const tries of [1, 2, 3]) {
        await waitFor(() => expect(held).toHaveLength(tries));
        held[tries - 1]!.lose();
      }
      await within(gate).findByText(/could not confirm whether Accept went through/);
    } finally {
      act(() => focusManager.setFocused(undefined));
    }
    await settled();
    expect(held).toHaveLength(3);
  });

  it("reads the preview again when a refusal comes during the reopened gate's first read", async () => {
    let version = 1;
    let old: (() => void) | undefined;
    let hold = false;
    const { fetchMock, held } = holding(APPLY, {
      preview: () => {
        const answer = json(preview(version));
        if (!hold) return answer;
        hold = false;
        return new Promise((done) => (old = () => done(answer)));
      },
    });
    renderAt(fetchMock);
    const first = await openGate();
    await pressAccept(first);
    await waitFor(() => expect(held).toHaveLength(1));
    leaving[0]![1](first);
    hold = true;
    const gate = await openGate();
    await waitFor(() => expect(old).toBeTruthy());
    version = 2;
    held[0]!.land(problem(409, "draft_changed"));
    await settled();
    old!();
    await pressAccept(gate);
    await waitFor(() => expect(held).toHaveLength(2));
    expect(writes(fetchMock)[1]!.body.expected_header_version).toBe(2);
  });

  it("sends one Accept for two clicks that come before the first is on screen", async () => {
    const { fetchMock, held } = holding(APPLY);
    renderAt(fetchMock);
    const gate = await openGate();
    await within(gate).findByText(/saves a snapshot/);
    const accept = within(gate).getByRole("button", { name: "Accept" });
    act(() => {
      accept.click();
      accept.click();
    });
    await settled();
    expect(writes(fetchMock)).toHaveLength(1);
    held[0]!.land(json(RECEIPT));
    expect(await screen.findByText(/Accepted\. The Plan is now version/)).toBeTruthy();
  });

  it("a match made meanwhile neither ends an Accept with no answer nor its message", async () => {
    let matched = true;
    const { fetchMock, held } = holding(APPLY, {
      draft: () => ({
        ...workspace(),
        reconciliation: matched
          ? { kind: "ready", reused_units: 1, new_units: 0, surplus_units: 0 }
          : { kind: "unresolved", conflicts: [] },
      }),
      preview: () => (matched ? json(preview(1)) : problem(409, "reconciliation_required")),
    });
    const both = vi.fn((path: string, init?: RequestInit) => {
      if (path !== RECONCILE) return fetchMock(path, init);
      matched = true;
      return Promise.resolve(json(workspace()));
    });
    const queryClient = renderAt(both as unknown as typeof fetchMock);
    const gate = await openGate();
    await pressAccept(gate);
    for (let send = 0; send < 3; send += 1) {
      await waitFor(() => expect(held).toHaveLength(send + 1));
      held[send]!.lose();
    }
    await within(gate).findByText(/could not confirm whether Accept went through/);
    // Checkoff changed elsewhere, so the gate matches the printed units again by itself.
    matched = false;
    await act(() => queryClient.invalidateQueries({ queryKey: ["core", "accept-preview"] }));
    await waitFor(() => expect(writes(both).map((sent) => sent.path)).toContain(RECONCILE));
    await within(gate).findByText(/saves a snapshot/);
    expect(within(gate).getByText(/could not confirm whether Accept went through/)).toBeTruthy();
    await pressAccept(gate);
    await waitFor(() => expect(held).toHaveLength(4));
    const accepts = writes(both).filter((sent) => sent.path === APPLY);
    expect(accepts[3]).toEqual(accepts[0]);
  });

  /** What Overview reads before it shows the Build and its workflow. */
  const overview: Record<string, () => Response> = {
    "/api/v2/plans/2": () =>
      json({
        id: 2,
        name: "Bracket kit",
        order_number: null,
        special_request: null,
        part_count: 2,
        accepted_progress: { kind: "empty" },
        build_stale: false,
        freshness: {
          status: "current",
          accepted_input_set_id: 1,
          accepted_at: "2026-10-02T00:05:00Z",
        },
        archived_at: null,
        last_used_at: null,
        customer: null,
        due_date: null,
      }),
    "/api/v2/plans/2/layers": () => json({ profile_id: 2, layers: [] }),
  };
  /** Holds the reads of `path` made before `land` is called. */
  const landing = (path: string, before: () => Response, after: () => Response) => {
    const { fetchMock, held } = holding(APPLY);
    const old: { answer: () => void; signal: AbortSignal | null | undefined }[] = [];
    let landed = false;
    let holdReads = false;
    const both = vi.fn((asked: string, init?: RequestInit) => {
      if (asked !== path) return Promise.resolve(overview[asked]?.() ?? fetchMock(asked, init));
      if (landed) return Promise.resolve(after());
      if (!holdReads) return Promise.resolve(before());
      return new Promise<Response>((done) =>
        old.push({ answer: () => done(before()), signal: init?.signal }),
      );
    });
    const land = () => {
      landed = true;
      held[0]!.land(json(RECEIPT));
    };
    return { fetchMock: both, held, old, land, hold: () => void (holdReads = true) };
  };

  it("History shows the new revision when its first read started before the Accept landed", async () => {
    const page =
      (...summaries: string[]) =>
      () =>
        json({
          plan_id: 2,
          entries: summaries.map((summary) => ({
            id: `revision:${summary}`,
            type: "revision",
            at: "2026-11-05T10:10:00.000Z",
            actor: "user",
            summary,
            link: { kind: "revision", id: summary },
          })),
          next_cursor: null,
        });
    const { fetchMock, held, old, land, hold } = landing(
      "/api/v2/plans/2/history",
      page("Accepted revision 4"),
      page("Accepted revision 5", "Accepted revision 4"),
    );
    renderAt(fetchMock);
    hold();
    const gate = await openGate();
    await pressAccept(gate);
    await waitFor(() => expect(held).toHaveLength(1));
    leaving[0]![1](gate);
    fireEvent.click(screen.getByRole("link", { name: "History" }));
    await waitFor(() => expect(old).toHaveLength(1));
    land();
    await settled();
    old[0]!.answer();
    expect(await screen.findByText("Accepted revision 5")).toBeTruthy();
  });

  it.each([
    ["Build", "/api/v2/plans/2"],
    ["Plan", "/api/v2/plans/2/drafts"],
    ["Builds", "/api/v2/plans"],
    ["next actions", "/api/v2/tasks"],
  ])("reads the %s again when its first read crossed the Accept", async (name, path) => {
    const drafts = () => json({ profile_id: 2, drafts: [DRAFT] });
    const empty = () => json({ profiles: [], tasks: [], unavailable: [] });
    const onBuilds = name === "Builds" || name === "next actions";
    const answer = overview[path] ?? (onBuilds ? empty : drafts);
    const { fetchMock, held, old, land, hold } = landing(path, answer, answer);
    const queryClient = renderAt(fetchMock);
    const gate = await openGate();
    await pressAccept(gate);
    await waitFor(() => expect(held).toHaveLength(1));
    leaving[0]![1](gate);
    hold();
    // Overview reads the Build. The Plan's own first read is behind the gate,
    // so only a dropped cache starts it again.
    if (name === "Plan")
      act(() => void queryClient.resetQueries({ queryKey: ["core", "plan", 2] }));
    else fireEvent.click(screen.getByRole("link", { name: onBuilds ? "Builds" : "Overview" }));
    await waitFor(() => expect(old).toHaveLength(1));
    const asked = () => fetchMock.mock.calls.filter(([url]) => url === path).length;
    const first = asked();
    land();
    await waitFor(() => expect(asked()).toBeGreaterThan(first));
    expect(old[0]!.signal!.aborted).toBe(true);
  });

  it("shows the units of the new Plan when Checkoff's first read crossed the Accept", async () => {
    const units = (version: number, filename: string) => () =>
      json({
        profile_id: 2,
        basis: {
          profile_id: 2,
          plan_version: version,
          plan_revision_id: version,
          plan_revision_digest: DIGEST,
          required_unit_mapping_digest: DIGEST,
        },
        plate_revision_id: null,
        parts: [
          {
            part_id: 11,
            filename,
            relative_path: filename,
            source_layer: "base",
            role: "part",
            quantity: 1,
            printed_count: 0,
            assembled_count: 0,
            units: [
              {
                token: `ppu_${String(version).padStart(32, "0")}`,
                unit_index: 0,
                object_name: filename,
                printed: false,
                assembled: false,
                plate: null,
              },
            ],
          },
        ],
      });
    const { fetchMock, held, old, land, hold } = landing(
      "/api/v2/plans/2/checkoff/units",
      units(4, "old-bracket.stl"),
      units(5, "new-bracket.stl"),
    );
    renderAt(fetchMock);
    const gate = await openGate();
    await pressAccept(gate);
    await waitFor(() => expect(held).toHaveLength(1));
    leaving[0]![1](gate);
    hold();
    fireEvent.click(screen.getByRole("link", { name: "Checkoff" }));
    await waitFor(() => expect(old).toHaveLength(1));
    land();
    await screen.findByRole("checkbox", { name: "new-bracket.stl unit 1" });
    await act(async () => old[0]!.answer());
    expect(screen.queryByRole("checkbox", { name: "old-bracket.stl unit 1" })).toBeNull();
  });

  it("shows the next action of a workflow whose first read crossed the Accept", async () => {
    const workflow = (label: string) => () =>
      json({
        build: { id: 2, name: "Bracket kit" },
        sources: { kind: "ready", attached_count: 1 },
        accepted_plan: { kind: "none" },
        working_plan: { kind: "none" },
        stock: { kind: "not_ready" },
        stages: [],
        next_action: {
          kind: "verify_prints",
          label,
          reason: "",
          stage_id: "checkoff",
          target: { plan_id: 2, tab: "checkoff", draft_id: null },
          draft_id: null,
          issue_count: null,
          item_count: null,
          unit_count: null,
        },
        active_work: {
          awaiting_verification: 0,
          failed_jobs: 0,
          failed_verifications: 0,
          printing_jobs: 0,
          queued_jobs: 0,
          remaining_units: 0,
          sending_jobs: 0,
          total_units: 0,
        },
      });
    const { fetchMock, held, old, land, hold } = landing(
      "/api/v2/plans/2/workflow",
      workflow("Accept the draft"),
      workflow("Print the Parts"),
    );
    renderAt(fetchMock);
    const gate = await openGate();
    await pressAccept(gate);
    await waitFor(() => expect(held).toHaveLength(1));
    leaving[0]![1](gate);
    hold();
    fireEvent.click(screen.getByRole("link", { name: "Overview" }));
    await waitFor(() => expect(old).toHaveLength(1));
    land();
    await settled();
    old[0]!.answer();
    expect(await screen.findByText("Print the Parts")).toBeTruthy();
    expect(screen.queryByText("Accept the draft")).toBeNull();
  });

  it.each([
    ["on", true],
    ["off", false],
  ])("sends a save queued behind a Plan refresh after that one, network %s", async (_, online) => {
    const { fetchMock: inner, held } = holding(APPLY);
    let saved = draftHeader(1);
    const reads: ((read: Response) => void)[] = [];
    let slow = false;
    const fetchMock = vi.fn((path: string, init?: RequestInit) => {
      if (path === "/api/v2/plans/2/drafts/9/header") return Promise.resolve(json(saved));
      if (path === "/api/v2/plans/2/drafts" && slow) {
        return new Promise<Response>((done) => reads.push(done));
      }
      if (path !== "/api/v2/plans/2/drafts/header" || init?.method !== "PUT") {
        return Promise.resolve(overview[path]?.() ?? inner(path, init));
      }
      slow = true;
      const { header, expected_header_version: expected } = JSON.parse(String(init.body));
      const { draft } = saved;
      if (expected !== draft!.header_version) {
        return Promise.resolve(problem(409, "header_changed"));
      }
      saved = { ...saved, draft: { ...draft!, header, header_version: expected + 1 } };
      const receipt = { profile_id: 2, draft_id: 9, header: saved.draft };
      return Promise.resolve(json({ receipt, header: saved }));
    }) as unknown as typeof inner;
    renderAt(fetchMock);
    const gate = await openGate();
    await pressAccept(gate);
    await waitFor(() => expect(held).toHaveLength(1));
    leaving[0]![1](gate);
    const type = (name: string, value: string) => {
      fireEvent.change(field(name), { target: { value } });
      fireEvent.blur(field(name));
    };
    type("Name", "Bracket kit v3");
    await waitFor(() => expect(reads).toHaveLength(1));
    type("Customer", "Beta");
    fireEvent.click(screen.getByRole("link", { name: "History" }));
    await settled();
    onlineManager.setOnline(online);
    held[0]!.land(problem(500, "internal"));
    // The save waits for the read that is on its way, which is not started again.
    await settled();
    expect(reads).toHaveLength(1);
    expect(saved.draft!.header.customer).not.toBe("Beta");
    slow = false;
    reads[0]!(json({ profile_id: 2, drafts: [DRAFT] }));
    await settled();
    onlineManager.setOnline(true);
    await waitFor(() => expect(saved.draft!.header.customer).toBe("Beta"));
    expect(saved.draft!.header.name).toBe("Bracket kit v3");
  });

  it("does not accept a new preview with Space held since before it", async () => {
    let version = 1;
    const asked = (version: number) => {
      const answer = preview(version);
      answer.changes.header = [{ field: "name", old: "Bracket kit", new: `Bracket v${version}` }];
      return answer;
    };
    const queryClient = renderAt(core({ preview: () => json(asked(version)) }));
    const gate = await openGate();
    await within(gate).findByText(/Bracket v1/);
    const accept = within(gate).getByRole("button", { name: "Accept" });
    accept.focus();
    fireEvent.keyDown(accept, { key: " ", code: "Space" });
    version = 2;
    await act(() => queryClient.invalidateQueries({ queryKey: ["core", "accept-preview"] }));
    await within(gate).findByText(/Bracket v2/);
    // The browser clicks a button when Space is let go, unless the page stops that.
    expect(fireEvent.keyUp(accept, { key: " ", code: "Space" })).toBe(false);
  });
});

describe("GRE-2506 an edit that is not saved is named until the user saves it or lets it go", () => {
  const HEADER = "/api/v2/plans/2/drafts/header";
  const SAVE = "/api/v2/plans/2/drafts/save";
  const NAME = "Name: Bracket kit v3";
  const BRACKET = "stl/bracket.stl quantity: 7";
  /** A core that refuses every edit unless `answer` says otherwise. */
  const refusing = (answer: Handler = () => undefined) =>
    core({
      write: (path, init) =>
        answer(path, init) ??
        (path === HEADER || path === SAVE ? problem(409, "header_changed") : undefined),
    });
  const edit = async (name: string, value: string) => {
    const box = await screen.findByRole<HTMLInputElement>("textbox", { name });
    fireEvent.change(box, { target: { value } });
    fireEvent.blur(box);
  };
  const BRACKETS = "Quantity of bracket.stl, blank for 2 from the Source";
  const refusal = () => screen.findByText(/^Not saved: /);
  const openGate = async () => {
    fireEvent.click(await screen.findByRole("button", { name: "Review and accept" }));
    return screen.findByRole("dialog", { name: "Accept this draft" });
  };
  const listed = (list: HTMLElement) =>
    within(list)
      .queryAllByRole("listitem")
      .map((item) => item.textContent);
  const notes = () => screen.queryByRole("region", { name: "Unsaved edits" });
  const leave = async () => {
    fireEvent.click(document.querySelector('a[href="/builds"]')!);
    await waitFor(() => expect(screen.queryByRole("textbox", { name: "Name" })).toBeNull());
  };
  const comeBack = async (router: ReturnType<typeof createMemoryRouter>) => {
    await act(() => router.navigate("/builds/2/plan"));
    await screen.findByRole("textbox", { name: "Name" });
  };

  it("names them in the gate, which accepts only once the user goes on without them", async () => {
    const fetchMock = refusing((path) => (path.endsWith("/apply") ? json(RECEIPT) : undefined));
    renderAt(fetchMock);
    await edit("Name", "Bracket kit v3");
    await refusal();
    await edit(BRACKETS, "7");
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(2));
    const gate = await openGate();
    const warning = await within(gate).findByRole("alert");
    expect(listed(warning)).toEqual([NAME, BRACKET]);
    const accept = within(gate).getByRole("button", { name: "Accept" });
    await within(gate).findByText("Save the edits named above, or go on without them.");
    fireEvent.click(accept);
    await act(() => new Promise((done) => setTimeout(done, 50)));
    expect(writes(fetchMock).filter(({ path }) => path.endsWith("/apply"))).toEqual([]);
    expect(
      within(gate).getByRole<HTMLButtonElement>("button", { name: "Stage for Apply" }).disabled,
    ).toBe(true);
    fireEvent.click(within(gate).getByRole("checkbox", { name: "Go on without them" }));
    expect(accept.getAttribute("aria-disabled")).toBeNull();
    fireEvent.click(accept);
    await screen.findByText(/^Accepted\./);
    expect(writes(fetchMock).filter(({ path }) => path.endsWith("/apply"))).toHaveLength(1);
    // They are still named, and nothing sends them to the next draft by itself.
    expect(listed(notes()!)).toEqual([NAME, BRACKET]);
    expect(field("Name").value).toBe("Bracket kit v2");
    const sent = writes(fetchMock).length;
    fireEvent.blur(field("Name"));
    await act(() => new Promise((done) => setTimeout(done, 50)));
    expect(writes(fetchMock)).toHaveLength(sent);
  });

  it("names an edit refused before the user left, until it is saved", async () => {
    let refuse = true;
    const fetchMock = refusing((path) =>
      path === HEADER && !refuse
        ? json({
            receipt: { profile_id: 2, draft_id: 9, header: draftHeader(2).draft },
            header: draftHeader(2),
          })
        : undefined,
    );
    const { router } = renderRouted(fetchMock);
    await edit("Name", "Bracket kit v3");
    await refusal();
    await leave();
    await comeBack(router);
    expect(listed(notes()!)).toEqual([NAME]);
    refuse = false;
    await edit("Name", "Bracket kit v3");
    await screen.findByText(/^Saved to the draft/);
    // Typing it again hid the note. Coming back shows that nothing is left of it.
    await leave();
    await comeBack(router);
    expect(notes()).toBeNull();
    expect(within(await openGate()).queryByRole("alert")).toBeNull();
  });

  it("names an edit refused after the user left, until it is dismissed", async () => {
    let refuse!: () => void;
    const fetchMock = refusing((path) =>
      path === SAVE
        ? new Promise<Response>((answer) => {
            refuse = () => answer(problem(409, "draft_changed"));
          })
        : undefined,
    );
    const { router } = renderRouted(fetchMock);
    await edit(BRACKETS, "7");
    await waitFor(() => expect(refuse).toBeTruthy());
    await leave();
    refuse();
    await act(() => new Promise((done) => setTimeout(done, 50)));
    await comeBack(router);
    expect(listed(notes()!)).toEqual([BRACKET]);
    const gate = await openGate();
    expect(listed(await within(gate).findByRole("alert"))).toEqual([BRACKET]);
    fireEvent.click(within(gate).getByRole("button", { name: "Cancel" }));
    fireEvent.click(screen.getByRole("button", { name: "Dismiss unsaved edits" }));
    await waitFor(() => expect(notes()).toBeNull());
    expect(within(await openGate()).queryByRole("alert")).toBeNull();
  });

  /** A core whose next read of the Plan after `hold` waits for `release`. */
  const slowRead = (inner = refusing()) => {
    let holding = false;
    const reads: (() => void)[] = [];
    const fetchMock = vi.fn((path: string, init?: RequestInit) => {
      const answer = inner(path, init);
      if (!holding || init?.method || path !== "/api/v2/plans/2/drafts") return answer;
      return new Promise<Response>((done) => reads.push(() => done(answer)));
    }) as typeof inner;
    const hold = async () => {
      await screen.findByRole("textbox", { name: "Name" });
      holding = true;
    };
    const release = () => {
      holding = false;
      reads.forEach((read) => read());
    };
    return { fetchMock, hold, release, reads };
  };

  it("names an edit refused just before the user left, while the Plan is read again", async () => {
    const { fetchMock, hold, release, reads } = slowRead();
    const { router } = renderRouted(fetchMock);
    await hold();
    await edit(BRACKETS, "7");
    await waitFor(() => expect(reads).toHaveLength(1));
    await leave();
    release();
    await comeBack(router);
    expect(listed(notes()!)).toEqual([BRACKET]);
  });

  it.each([
    ["quantity", BRACKETS, "7", "07", BRACKET],
    ["name", "Name", "Bracket kit v3", "Bracket kit v3 ", NAME],
  ])(
    "names a refused %s that the user typed another way while the Plan is read again",
    async (_, box, value, same, name) => {
      const { fetchMock, hold, release, reads } = slowRead();
      renderAt(fetchMock);
      await hold();
      await edit(box, value);
      await waitFor(() => expect(reads).toHaveLength(1));
      await edit(box, same);
      release();
      // The user changed the field, so leaving it sends the value again.
      await waitFor(() => expect(writes(fetchMock)).toHaveLength(2));
      await refusal();
      const warning = await within(await openGate()).findByRole("alert");
      expect(listed(warning).map((item) => item!.trim())).toEqual([name]);
    },
  );

  it("does not name a quantity that another window has saved, and asks again without it", async () => {
    let saved: number | null = null;
    const inner = refusing();
    const fetchMock = vi.fn((path: string, init?: RequestInit) =>
      saved !== null && !init?.method && path === "/api/v2/plans/2/drafts/9"
        ? Promise.resolve(json(overridden(saved)))
        : inner(path, init),
    ) as typeof inner;
    const { router, queryClient } = renderRouted(fetchMock);
    await edit("Name", "Bracket kit v3");
    await refusal();
    await edit(BRACKETS, "7");
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(2));
    await refusal();
    const gate = await openGate();
    const goOn = () => within(gate).getByRole<HTMLInputElement>("checkbox", { name: /^Go on/ });
    expect(listed(await within(gate).findByRole("alert"))).toEqual([NAME, BRACKET]);
    fireEvent.click(goOn());
    expect(goOn().checked).toBe(true);
    saved = 7;
    await act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
    await waitFor(() => expect(listed(within(gate).getByRole("alert"))).toEqual([NAME]));
    expect(goOn().checked).toBe(false);
    fireEvent.click(within(gate).getByRole("button", { name: "Cancel" }));
    await leave();
    await comeBack(router);
    expect(listed(notes()!)).toEqual([NAME]);
  });

  /** A core that refuses this window's edits while another window saves what `held` says. */
  const shared = () => {
    const held = { customer: "Acme", gear: 4, version: 1, open: true, failing: false };
    const reads: (() => void)[] = [];
    let slow = false;
    const inner = refusing((path) => {
      if (!path.endsWith("/apply")) return undefined;
      held.open = false;
      return json(RECEIPT);
    });
    const now = (path: string) => {
      const { draft, ...header } = draftHeader(held.version);
      if (path.endsWith("/accept-preview")) return json(preview(held.version));
      if (path === "/api/v2/plans/2/drafts")
        return json({ profile_id: 2, drafts: held.open ? [DRAFT] : [] });
      if (path === "/api/v2/plans/2/drafts/9/header")
        return json({
          ...header,
          draft: { ...draft!, header: { ...draft!.header, customer: held.customer } },
        });
      return json({
        ...workspace(),
        parts: [part(11, "bracket.stl", true, null), part(12, "gear.stl", false, held.gear)],
      });
    };
    const fetchMock = vi.fn((path: string, init?: RequestInit) => {
      if (init?.method || !/\/drafts(\/9(\/header|\/accept-preview)?)?$/.test(path)) {
        return inner(path, init);
      }
      if (held.failing && !path.endsWith("/accept-preview")) {
        return Promise.resolve(problem(500, "internal"));
      }
      return slow && !path.endsWith("/accept-preview")
        ? new Promise<Response>((done) => reads.push(() => done(now(path))))
        : Promise.resolve(now(path));
    }) as typeof inner;
    const release = async () => {
      slow = false;
      reads.forEach((read) => read());
      await act(() => new Promise((done) => setTimeout(done, 50)));
    };
    return { fetchMock, held, reads, hold: () => void (slow = true), release };
  };
  const GEARS = "Quantity of gear.stl, blank for 2 from the Source";

  it.each([
    ["customer", "Customer", "Acme2", "Acme", "Customer: Acme"],
    ["quantity", GEARS, "7", "4", "stl/gear.stl quantity: 4"],
  ])(
    "names a refused %s set back to the old value while another window's is being read",
    async (_, box, value, old, name) => {
      const { fetchMock, held, reads, hold, release } = shared();
      renderAt(fetchMock);
      await screen.findByRole("textbox", { name: box });
      hold();
      await edit(box, value);
      await waitFor(() => expect(reads.length).toBeGreaterThan(0));
      Object.assign(held, { customer: "Beta", gear: 6, version: 2 });
      await edit(box, old);
      await release();
      await refusal();
      expect(field(box).value).toBe(old);
      const gate = await openGate();
      expect(listed(await within(gate).findByRole("alert"))).toEqual([name]);
      fireEvent.click(within(gate).getByRole("checkbox", { name: "Go on without them" }));
      const accept = within(gate).getByRole("button", { name: "Accept" });
      await waitFor(() => expect(accept.getAttribute("aria-disabled")).toBeNull());
      fireEvent.click(accept);
      await screen.findByText(/^Accepted\./);
      const sent = writes(fetchMock).length;
      const customer = field("Customer");
      fireEvent.focus(customer);
      fireEvent.blur(customer);
      await release();
      expect(writes(fetchMock)).toHaveLength(sent);
    },
  );

  it.each([
    ["Customer", "Acme2", "Acme", "Beta"],
    [GEARS, "7", "4", "6"],
  ])("forgets what was typed in %s once it is set back", async (box, value, old, others) => {
    const { fetchMock, held } = shared();
    const queryClient = renderAt(fetchMock);
    const input = await screen.findByRole<HTMLInputElement>("textbox", { name: box });
    fireEvent.change(input, { target: { value } });
    fireEvent.change(input, { target: { value: old } });
    fireEvent.blur(input);
    Object.assign(held, { customer: "Beta", gear: 6, version: 2 });
    await act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
    await waitFor(() => expect(input.value).toBe(others));
    const accept = within(await openGate()).getByRole("button", { name: "Accept" });
    await waitFor(() => expect(accept.getAttribute("aria-disabled")).toBeNull());
    expect(writes(fetchMock)).toEqual([]);
  });

  it("drops an edit from the gate that another window saved since the Plan was read", async () => {
    const { fetchMock, held } = shared();
    renderAt(fetchMock);
    await edit(GEARS, "7");
    await refusal();
    await waitFor(() => expect(screen.queryByText("Saving to the draft")).toBeNull());
    Object.assign(held, { gear: 7, version: 2 });
    const gate = await openGate();
    const accept = within(gate).getByRole("button", { name: "Accept" });
    await waitFor(() => expect(accept.getAttribute("aria-disabled")).toBeNull());
    expect(within(gate).queryByRole("alert")).toBeNull();
  });

  it.each([
    ["Customer", "Acme2", "Acme", "Customer: Acme"],
    [GEARS, "7", "4", "stl/gear.stl quantity: 4"],
  ])(
    "accepts nothing while the Plan cannot be read, and then names what was set back in %s",
    async (box, value, old, name) => {
      const { fetchMock, held } = shared();
      renderAt(fetchMock);
      await screen.findByRole("textbox", { name: box });
      Object.assign(held, { customer: "Beta", gear: 6, version: 2, failing: true });
      await edit(box, value);
      await refusal();
      await waitFor(() => expect(screen.queryByText("Saving to the draft")).toBeNull());
      // This page still shows the old value, so there seems to be nothing left to save.
      await edit(box, old);
      expect(writes(fetchMock)).toHaveLength(1);
      const gate = await openGate();
      await within(gate).findByText(/^The Plan could not be read, so/);
      const accept = within(gate).getByRole("button", { name: "Accept" });
      expect(accept.getAttribute("aria-disabled")).toBe("true");
      held.failing = false;
      fireEvent.click(within(gate).getByRole("button", { name: "Check again" }));
      await waitFor(() => expect(within(gate).queryByText(/^The Plan could not/)).toBeNull());
      expect(listed(within(gate).getByRole("alert"))).toEqual([name]);
      fireEvent.click(within(gate).getByRole("checkbox", { name: "Go on without them" }));
      await waitFor(() => expect(accept.getAttribute("aria-disabled")).toBeNull());
    },
  );

  it("forgets a quantity once it has been read as saved, whatever becomes of it later", async () => {
    const { fetchMock, held } = shared();
    const queryClient = renderAt(fetchMock);
    const input = await screen.findByRole<HTMLInputElement>("textbox", { name: GEARS });
    const reread = () =>
      act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
    await edit(GEARS, "7");
    await refusal();
    Object.assign(held, { gear: 7, version: 2 });
    await reread();
    Object.assign(held, { gear: 8, version: 3 });
    await reread();
    await waitFor(() => expect(input.value).toBe("8"));
    expect(notes()).toBeNull();
    // Another window accepts it: with no draft, nothing on the page shows the quantity.
    held.open = false;
    await reread();
    await screen.findByRole("button", { name: "Start a draft" });
    expect(notes()).toBeNull();
  });

  it("asks again when an edit leaves the list and comes back after the user chose", async () => {
    const { fetchMock, held } = shared();
    const queryClient = renderAt(fetchMock);
    // A blank name sends nothing, so the customer stays typed.
    await edit("Name", "");
    await edit("Customer", "Beta");
    const gate = await openGate();
    const goOn = () => within(gate).getByRole<HTMLInputElement>("checkbox", { name: /^Go on/ });
    const both = ["Name: (blank)", "Customer: Beta"];
    expect(listed(await within(gate).findByRole("alert"))).toEqual(both);
    fireEvent.click(goOn());
    const reads = async (customer: string, version: number, names: string[]) => {
      Object.assign(held, { customer, version });
      await act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
      await waitFor(() => expect(listed(within(gate).getByRole("alert"))).toEqual(names));
    };
    await reads("Beta", 2, both.slice(0, 1));
    await reads("Gamma", 3, both);
    expect(goOn().checked).toBe(false);
  });

  /** A core that checks what a save was made against, as Rust does, in draft 9 and then in 17. */
  const replacing = () => {
    const now = { draftId: 9, version: 1, digest: 0, customer: "Acme", gear: 4 as number | null };
    const saves: { draftId: number; value: unknown }[] = [];
    let answers: (() => void)[] | null = [];
    const draft = () => ({
      ...DRAFT,
      draft_id: now.draftId,
      snapshot_digest: String(now.digest).repeat(64),
    });
    const header = () => {
      const { draft: held, ...rest } = draftHeader(now.version);
      const { customer } = now;
      const as = { ...held!, header: { ...held!.header, customer } };
      return { ...rest, draft_id: now.draftId, draft: as };
    };
    // As in Rust, every draft gives its Parts new IDs.
    const partId = (id: number) => now.draftId * 100 + id;
    const parts = () => ({
      ...workspace(draft()),
      parts: [
        part(partId(1), "bracket.stl", true, null),
        part(partId(2), "gear.stl", false, now.gear),
      ],
    });
    // As in Rust, a new customer leaves the snapshot of the Parts as it was, and the reverse.
    const change = (to: Partial<typeof now>) => {
      const isNew = to.draftId !== undefined;
      const version = now.version + (isNew || to.customer !== undefined ? 1 : 0);
      const digest = now.digest + (isNew || to.gear !== undefined ? 1 : 0);
      Object.assign(now, to, { version, digest });
    };
    const save = (path: string, init: RequestInit) => {
      const body = JSON.parse(String(init.body));
      const { draft_id: draftId, snapshot_digest: digest } = body.expected_draft;
      const stale = draftId !== now.draftId || digest !== draft().snapshot_digest;
      const value = path === HEADER ? body.header.customer : body.decisions[0].value;
      saves.push({ draftId, value });
      if (stale || (path === HEADER && body.expected_header_version !== now.version)) {
        return problem(409, path === HEADER ? "header_changed" : "draft_changed");
      }
      change(path === HEADER ? { customer: value } : { gear: value });
      if (path === HEADER) {
        const receipt = { profile_id: 2, draft_id: now.draftId, header: header().draft };
        return json({ receipt, header: header() });
      }
      const receipt = {
        profile_id: 2,
        draft_id: now.draftId,
        reconciliation_id: 1,
        snapshot_digest: draft().snapshot_digest,
        saved_at: "2026-11-07T00:00:00.000Z",
      };
      return json({ receipt, workspace: parts() });
    };
    const inner = core();
    const fetchMock = vi.fn((path: string, init?: RequestInit) => {
      if (init?.method && (path === HEADER || path === SAVE)) {
        if (!answers) return Promise.resolve(save(path, init));
        return new Promise<Response>((done) => answers!.push(() => done(save(path, init))));
      }
      if (init?.method || path === HEADER || !path.startsWith("/api/v2/plans/2/drafts")) {
        return inner(path, init);
      }
      if (path.endsWith("/drafts")) return json({ profile_id: 2, drafts: [draft()] });
      if (path.endsWith("/header")) return json(header());
      if (!path.endsWith("/accept-preview")) return json(parts());
      const shown = preview(now.version);
      const { draft_id: id, snapshot_digest: digest } = draft();
      const revision = { ...shown.revision, draft_id: id, expected_snapshot_digest: digest };
      return json({ ...shown, revision });
    }) as unknown as ReturnType<typeof core>;
    const answer = () => {
      const waiting = answers!;
      answers = null;
      waiting.forEach((go) => go());
    };
    return { fetchMock, now, saves, change, answer, waiting: () => answers?.length ?? 0 };
  };

  it.each([
    ["Customer", "Acme2", "Acme2 ", "another draft", { draftId: 17, customer: "Beta" }],
    ["Customer", "Acme2", "Acme3", "another draft", { draftId: 17, customer: "Beta" }],
    ["Customer", "Acme2", "Acme3", "a newer value", { customer: "Beta" }],
    [GEARS, "7", "07", "another draft", { draftId: 17, gear: 6 }],
    [GEARS, "7", "8", "another draft with the same value", { draftId: 17 }],
    [GEARS, "7", "8", "a newer value", { gear: 6 }],
  ])(
    "does not send %s %s, then %s, to %s that came while they waited (GRE-2557)",
    async (box, first, second, _, elsewhere) => {
      const { fetchMock, now, saves, change, answer, waiting } = replacing();
      renderAt(fetchMock);
      await edit(box, first);
      await waitFor(() => expect(waiting()).toBe(1));
      await edit(box, second);
      change(elsewhere);
      const saved = { ...now };
      answer();
      // A Part's row goes with its draft, so the note names what was typed in it.
      const rowIsNew = box === GEARS && now.draftId === 17;
      await (rowIsNew ? waitFor(() => expect(notes()).toBeTruthy()) : refusal());
      await act(() => new Promise((done) => setTimeout(done, 50)));
      expect(saves).toHaveLength(1);
      expect(now).toEqual(saved);
      expect(field(box).value).toBe(rowIsNew ? String(now.gear) : second);
      if (rowIsNew) {
        expect(listed(notes()!)).toEqual([`stl/gear.stl quantity: ${Number(second)}`]);
        fireEvent.change(field(box), { target: { value: second } });
      } else if (now.draftId === 17) {
        // In another draft, only Enter or typing sends it.
        fireEvent.focus(field("Name"));
        fireEvent.blur(field("Name"));
        fireEvent.blur(field(box));
        await act(() => new Promise((done) => setTimeout(done, 50)));
        expect(saves).toHaveLength(1);
      }
      fireEvent.keyDown(field(box), { key: "Enter" });
      await screen.findByText(/^Saved to the draft/);
      expect(saves).toHaveLength(2);
      expect(saves[1]!.draftId).toBe(now.draftId);
    },
  );

  it.each([
    ["Customer", "Acme2", "Acme2 ", { draftId: 17, customer: "Beta" }],
    ["Customer", "Acme2", "Acme2 ", { customer: "Beta" }],
    [GEARS, "7", "07", { draftId: 17, gear: 6 }],
    [GEARS, "7", "07", { gear: 6 }],
  ])(
    "does not send %s %s again when typed as %s before the page has read what replaced it",
    async (box, first, second, elsewhere) => {
      const { fetchMock, now, saves, change, answer, waiting } = replacing();
      const reads: (() => void)[] = [];
      let slow = false;
      const slowly = vi.fn(async (path: string, init?: RequestInit) => {
        if (slow && !init?.method && path.endsWith("/drafts")) {
          await new Promise<void>((done) => reads.push(done));
        }
        return fetchMock(path, init);
      }) as unknown as typeof fetchMock;
      renderAt(slowly);
      await edit(box, first);
      await waitFor(() => expect(waiting()).toBe(1));
      change(elsewhere);
      const saved = { ...now };
      slow = true;
      answer();
      await waitFor(() => expect(reads).toHaveLength(1));
      await edit(box, second);
      slow = false;
      reads[0]!();
      const rowIsNew = box === GEARS && now.draftId === 17;
      await (rowIsNew ? waitFor(() => expect(notes()).toBeTruthy()) : refusal());
      await act(() => new Promise((done) => setTimeout(done, 50)));
      expect(saves).toHaveLength(1);
      expect(now).toEqual(saved);
      expect(field(box).value).toBe(rowIsNew ? String(now.gear) : second);
    },
  );

  it.each([
    ["Customer", "Acme2", "Acme3"],
    [GEARS, "7", "8"],
  ])("still sends %s %s, then %s, when only this window changes it", async (box, first, second) => {
    const { fetchMock, now, saves, answer, waiting } = replacing();
    renderAt(fetchMock);
    await edit(box, first);
    await waitFor(() => expect(waiting()).toBe(1));
    await edit(box, second);
    answer();
    await waitFor(() => expect(saves).toHaveLength(2));
    await screen.findByText(/^Saved to the draft/);
    expect(String(box === GEARS ? now.gear : now.customer)).toBe(second);
  });

  it.each([
    ["Customer", "Acme2", ["Acme3", "Acme4"], { customer: "Beta" }, { customer: "Acme2" }],
    [GEARS, "7", ["5", "8"], { gear: 6 }, { gear: 7 }],
  ])(
    "does not send %s over the %s that another window set after this one's was replaced",
    async (box, first, [second, third], others, again) => {
      const { fetchMock, now, saves, change, answer, waiting } = replacing();
      const queryClient = renderAt(fetchMock);
      await edit(box, first);
      await waitFor(() => expect(waiting()).toBe(1));
      answer();
      await screen.findByText(/^Saved to the draft/);
      change(others);
      await act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
      await waitFor(() => expect(field(box).value).toBe(String(Object.values(others)[0])));
      change(again);
      const saved = { ...now };
      // Both go in one turn. The core refuses the first, and the second waits behind it.
      await edit(box, second!);
      await edit(box, third!);
      await refusal();
      await act(() => new Promise((done) => setTimeout(done, 50)));
      expect(saves).toHaveLength(2);
      expect(now).toEqual(saved);
      expect(field(box).value).toBe(third);
    },
  );

  it("names every refused edit, not only the last one", async () => {
    const { fetchMock } = shared();
    renderAt(fetchMock);
    await edit("Customer", "Acme2");
    await refusal();
    await edit(GEARS, "7");
    await screen.findByText(
      /^Not saved: .+ Not saved: Customer: Acme2; stl\/gear\.stl quantity: 7\.$/,
    );
  });

  it("does not list a typed quantity that the next draft held, once that one changes", async () => {
    const { fetchMock, change, answer, waiting } = replacing();
    const { router } = renderRouted(fetchMock);
    await edit("Customer", "Acme2");
    await waitFor(() => expect(waiting()).toBe(1));
    // Still in the field when the other draft comes.
    fireEvent.change(field(GEARS), { target: { value: "7" } });
    change({ draftId: 17, gear: 7 });
    answer();
    await refusal();
    await waitFor(() => expect(field(GEARS).value).toBe("7"));
    expect(notes()).toBeNull();
    await leave();
    change({ gear: 6 });
    await comeBack(router);
    await waitFor(() => expect(field(GEARS).value).toBe("6"));
    expect(listed(notes()!)).toEqual(["Customer: Acme2"]);
    expect(listed(await within(await openGate()).findByRole("alert"))).toEqual(["Customer: Acme2"]);
  });

  it("names a quantity set back before the Plan was read again, when the user leaves", async () => {
    const { fetchMock: inner, change, answer, waiting } = replacing();
    const { fetchMock, hold, release, reads } = slowRead(inner);
    const { router } = renderRouted(fetchMock);
    await edit(GEARS, "7");
    await waitFor(() => expect(waiting()).toBe(1));
    change({ gear: 6 });
    await hold();
    answer();
    await waitFor(() => expect(reads).toHaveLength(1));
    // The page still shows the Plan from before the other window's change.
    fireEvent.change(field(GEARS), { target: { value: "4" } });
    await leave();
    release();
    await comeBack(router);
    await waitFor(() => expect(field(GEARS).value).toBe("6"));
    expect(listed(notes()!)).toEqual(["stl/gear.stl quantity: 4"]);
  });

  it("keeps a typed customer that only an older draft held, when the user leaves", async () => {
    const { fetchMock, change } = replacing();
    const { router, queryClient } = renderRouted(fetchMock);
    await screen.findByDisplayValue("Acme");
    change({ draftId: 17, customer: "Beta" });
    // As when a restore in History reads the Plan first.
    await act(() => queryClient.fetchQuery(planQuery(2)));
    await screen.findByDisplayValue("Beta");
    fireEvent.change(field("Customer"), { target: { value: "Acme" } });
    await leave();
    await comeBack(router);
    expect(field("Customer").value).toBe("Beta");
    await waitFor(() => expect(notes() && listed(notes()!)).toEqual(["Customer: Acme"]));
  });

  /** The next read of the Plan holds what the core has now, but arrives at `release`. */
  const slowReads = (inner: ReturnType<typeof replacing>["fetchMock"]) => {
    let held: (() => void)[] | null = null;
    const fetchMock = vi.fn((path: string, init?: RequestInit) => {
      const answer = inner(path, init);
      // It reads the draft's header beside its Parts, after everything else.
      if (!held || init?.method || !/drafts\/\d+\/header$/.test(path)) return answer;
      return new Promise<Response>((done) => held!.push(() => done(answer)));
    }) as unknown as typeof inner;
    const release = () => {
      held?.forEach((go) => go());
      held = null;
    };
    return { fetchMock, hold: () => (held = []), release, waiting: () => held?.length ?? 0 };
  };
  const goTo = (router: ReturnType<typeof createMemoryRouter>, tab: string) =>
    act(() => router.navigate(`/builds/2/${tab}`));

  it("keeps a quantity that was sent before a read began and refused after it", async () => {
    const { fetchMock: inner, change, answer, waiting: saving } = replacing();
    const { fetchMock, hold, release, waiting } = slowReads(inner);
    const { router } = renderRouted(fetchMock);
    await edit(GEARS, "7");
    await waitFor(() => expect(saving()).toBe(1));
    change({ gear: 7 });
    await goTo(router, "sources");
    hold();
    await goTo(router, "plan");
    await waitFor(() => expect(waiting()).toBe(1));
    change({ gear: 6 });
    await goTo(router, "sources");
    await act(async () => answer());
    await act(async () => release());
    await act(() => new Promise((go) => setTimeout(go, 20)));
    await goTo(router, "plan");
    const gate = await openGate();
    await waitFor(() => expect(listed(gate)).toContain("stl/gear.stl quantity: 7"));
  });

  it("keeps a quantity typed after a read began that shows it, when the user leaves the field", async () => {
    const { fetchMock: inner, saves, change } = replacing();
    const { fetchMock, hold, release, waiting } = slowReads(inner);
    const { router } = renderRouted(fetchMock);
    await screen.findByRole("textbox", { name: GEARS });
    await goTo(router, "sources");
    change({ gear: 7 });
    hold();
    await goTo(router, "plan");
    await waitFor(() => expect(waiting()).toBe(1));
    change({ gear: 6 });
    fireEvent.change(field(GEARS), { target: { value: "7" } });
    await act(async () => release());
    await act(() => new Promise((go) => setTimeout(go, 20)));
    fireEvent.blur(field(GEARS));
    expect(saves).toEqual([]);
    expect(field(GEARS).value).toBe("7");
    const gate = await openGate();
    await waitFor(() => expect(listed(gate)).toContain("stl/gear.stl quantity: 7"));
  });

  it.each([
    [GEARS, "7", "6", { gear: 6 }],
    ["Customer", "Acme2", "Beta", { customer: "Beta" }],
  ])(
    "drops the refusal of %s once it is set to the value saved elsewhere",
    async (name, refused, saved, elsewhere) => {
      const { fetchMock: inner, change, answer, waiting: saving, saves } = replacing();
      const { fetchMock, hold, release, waiting } = slowReads(inner);
      renderAt(fetchMock);
      await edit(name, refused);
      await waitFor(() => expect(saving()).toBe(1));
      change(elsewhere);
      hold();
      answer();
      // The core refused it, and the Plan is being read again.
      await waitFor(() => expect(waiting()).toBeGreaterThan(0));
      fireEvent.change(field(name), { target: { value: saved } });
      await act(async () => release());
      await waitFor(() => expect(screen.queryByText("Saving to the draft")).toBeNull());
      fireEvent.blur(field(name));
      await act(() => new Promise((go) => setTimeout(go, 20)));
      expect(screen.queryByText(/^(Not saved|Save not confirmed)/)).toBeNull();
      expect(field(name).value).toBe(saved);
      expect(saves).toHaveLength(1);
    },
  );

  it("drops only the edits it showed when the user dismisses them", async () => {
    const { fetchMock: inner, change, answer, waiting: saving } = replacing();
    const { fetchMock, hold, release, waiting } = slowReads(inner);
    const { router } = renderRouted(fetchMock);
    await edit("Customer", "Acme2");
    await waitFor(() => expect(saving()).toBe(1));
    change({ customer: "Beta" });
    answer();
    await refusal();
    await leave();
    change({ draftId: 17, gear: 7 });
    hold();
    await comeBack(router);
    await waitFor(() => expect(waiting()).toBe(1));
    change({ gear: 6 });
    fireEvent.change(field(GEARS), { target: { value: "7" } });
    await act(async () => release());
    // The Plan that came shows 7, so the list does not name what was typed.
    await waitFor(() => expect(listed(notes()!)).toEqual(["Customer: Acme2"]));
    fireEvent.click(screen.getByRole("button", { name: "Dismiss unsaved edits" }));
    const gate = await openGate();
    await waitFor(() => expect(listed(gate)).toContain("stl/gear.stl quantity: 7"));
    expect(listed(gate)).not.toContain("Customer: Acme2");
    fireEvent.click(within(gate).getByRole("checkbox", { name: "Go on without them" }));
    const press = (name: string) => within(gate).getByRole<HTMLButtonElement>("button", { name });
    await waitFor(() => expect(press("Accept").getAttribute("aria-disabled")).toBeNull());
    expect(press("Stage for Apply").disabled).toBe(false);
  });

  it.each([
    ["typed after", { draftId: 17, gear: 7 }],
    ["refused after", { gear: 7 }],
  ])(
    "keeps a quantity that was %s a read began, though that read holds it",
    async (when, first) => {
      const { fetchMock: inner, change, answer, waiting: saving } = replacing();
      const { fetchMock, hold, release, waiting } = slowReads(inner);
      const { router } = renderRouted(fetchMock);
      await screen.findByRole("textbox", { name: GEARS });
      await goTo(router, "sources");
      change(first);
      hold();
      await goTo(router, "plan");
      // That read holds the first value. Then the other window saves another one.
      await waitFor(() => expect(waiting()).toBe(1));
      change({ gear: 6 });
      fireEvent.change(field(GEARS), { target: { value: "7" } });
      if (when === "refused after") {
        fireEvent.blur(field(GEARS));
        await waitFor(() => expect(saving()).toBe(1));
        await goTo(router, "sources");
        await act(async () => answer());
      }
      await act(async () => release());
      await act(() => new Promise((go) => setTimeout(go, 20)));
      if (when === "refused after") await goTo(router, "plan");
      const gate = await openGate();
      await waitFor(() => expect(listed(gate)).toContain("stl/gear.stl quantity: 7"));
    },
  );

  it.each([
    ["a later one", false],
    ["one sent in the same millisecond", true],
  ])("does not call a save refused that was only not confirmed, after %s", async (_, isAtOnce) => {
    if (isAtOnce) vi.spyOn(Date, "now").mockReturnValue(Date.now());
    const { fetchMock: inner, answer } = replacing();
    const fetchMock = vi.fn((path: string, init?: RequestInit) =>
      path === HEADER && init?.method
        ? Promise.resolve(problem(503, "outcome_unknown"))
        : inner(path, init),
    ) as unknown as typeof inner;
    renderAt(fetchMock);
    await edit("Customer", "Acme2");
    await screen.findByText(/^Save not confirmed: /);
    answer();
    await edit(GEARS, "7");
    await screen.findByText(
      "Save not confirmed: Customer: Acme2. Enter again what you still need.",
    );
  });

  it("keeps a save that was not confirmed apart from a later one that was refused", async () => {
    const { fetchMock: inner, change, answer } = replacing();
    const fetchMock = vi.fn((path: string, init?: RequestInit) =>
      path === HEADER && init?.method
        ? Promise.resolve(problem(503, "outcome_unknown"))
        : inner(path, init),
    ) as unknown as typeof inner;
    renderAt(fetchMock);
    await edit("Customer", "Acme2");
    await screen.findByText(/^Save not confirmed: /);
    answer();
    change({ gear: 6 });
    await edit(GEARS, "7");
    await screen.findByText(
      /^Not saved: .+ Not saved: stl\/gear\.stl quantity: 7\. Save not confirmed: Customer: Acme2\.$/,
    );
  });

  it("sends no waiting quantity over the same one from another window, sent there first", async () => {
    const { fetchMock, now, saves, change, answer, waiting } = replacing();
    renderAt(fetchMock);
    await edit("Customer", "Acme2");
    await waitFor(() => expect(waiting()).toBe(1));
    await edit(GEARS, "8");
    await edit(GEARS, "7");
    change({ gear: 7 });
    const saved = { ...now };
    answer();
    await refusal();
    await act(() => new Promise((done) => setTimeout(done, 50)));
    expect(saves).toHaveLength(1);
    expect(now).toEqual(saved);
  });

  /** `replacing`, with the answer to the first save held after it has landed. */
  const lateAnswer = () => {
    const replaced = replacing();
    replaced.answer();
    const late: { arrive?: () => void } = {};
    const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
      const response = await replaced.fetchMock(path, init);
      if (init?.method && !late.arrive) await new Promise<void>((done) => (late.arrive = done));
      return response;
    }) as unknown as typeof replaced.fetchMock;
    return { ...replaced, fetchMock, late };
  };

  it.each([
    ["Customer", "Acme2", "Acme3", { customer: "Beta" }, { customer: "Acme2" }],
    [GEARS, "7", "8", { gear: 6 }, { gear: 7 }],
  ])(
    "sends no waiting %s once a read shows that another window replaced the one before (GRE-2566)",
    async (box, first, second, replacement, again) => {
      const { fetchMock, now, saves, change, late } = lateAnswer();
      const queryClient = renderAt(fetchMock);
      await edit(box, first);
      await waitFor(() => expect(late.arrive).toBeTruthy());
      await edit(box, second);
      change(replacement);
      await act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
      change(again);
      const theirs = { ...now };
      late.arrive!();
      await refusal();
      await act(() => new Promise((done) => setTimeout(done, 50)));
      expect(saves).toHaveLength(1);
      expect(now).toEqual(theirs);
      expect(field(box).value).toBe(second);
    },
  );

  it("sends a waiting quantity when another window changed only the customer", async () => {
    const { fetchMock, now, saves, change, answer, waiting } = replacing();
    const queryClient = renderAt(fetchMock);
    await screen.findByDisplayValue("Acme");
    change({ customer: "Beta" });
    await edit(GEARS, "7");
    await waitFor(() => expect(waiting()).toBe(1));
    await edit(GEARS, "8");
    await act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
    answer();
    await waitFor(() => expect(saves).toHaveLength(2));
    await screen.findByText(/^Saved to the draft/);
    expect(now).toMatchObject({ customer: "Beta", gear: 8 });
  });

  it.each([
    ["Customer", "Acme2", "Acme3", { customer: "Beta" }],
    [GEARS, "7", "8", { gear: 6 }],
  ])(
    "does not send %s over a value that came while the field still showed the one before",
    async (box, first, second, replacement) => {
      const { fetchMock, now, saves, change, late } = lateAnswer();
      const queryClient = renderAt(fetchMock);
      await edit(box, first);
      await waitFor(() => expect(late.arrive).toBeTruthy());
      change(replacement);
      const theirs = { ...now };
      await act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
      expect(field(box).value).toBe(first);
      await edit(box, second);
      late.arrive!();
      await refusal();
      await act(() => new Promise((done) => setTimeout(done, 50)));
      expect(saves).toHaveLength(1);
      expect(now).toEqual(theirs);
      expect(field(box).value).toBe(second);
    },
  );

  it.each([
    ["typed again", "8", "8"],
    ["sent again with Enter", null, "7"],
  ])(
    "does not send a refused quantity %s before the page showed the refusal (GRE-2572)",
    async (_, text, kept) => {
      const { fetchMock: inner, now, saves, change, answer, waiting: saving } = replacing();
      const { fetchMock, hold, release, waiting } = slowReads(inner);
      const queryClient = renderAt(fetchMock);
      await edit(GEARS, "7");
      await waitFor(() => expect(saving()).toBe(1));
      change({ gear: 6 });
      const theirs = { ...now };
      await act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
      hold();
      answer();
      // The refusal is in. The page waits for the read after it, and says only that it is saving.
      await waitFor(() => expect(waiting()).toBe(1));
      expect(saves).toHaveLength(1);
      expect(field(GEARS).value).toBe("7");
      if (text) await edit(GEARS, text);
      else fireEvent.keyDown(field(GEARS), { key: "Enter" });
      await act(async () => release());
      await refusal();
      await act(() => new Promise((done) => setTimeout(done, 50)));
      expect(now).toEqual(theirs);
      expect(field(GEARS).value).toBe(kept);
      // Now the page has said so, and Enter sends it.
      fireEvent.keyDown(field(GEARS), { key: "Enter" });
      await waitFor(() => expect(now.gear).toBe(Number(kept)));
      fireEvent.blur(field(GEARS));
      await screen.findByText(/^Saved to the draft/);
      expect(saves).toHaveLength(2);
    },
  );

  it.each([
    [GEARS, "7", "8", "after", { gear: 4 }],
    [GEARS, "7", "8", "before", { gear: 4 }],
    ["Customer", "Acme2", "Acme3", "after", { customer: "Acme" }],
    ["Customer", "Acme2", "Acme3", "before", { customer: "Acme" }],
  ])(
    "sends no %s over the first value, which another window restored after %s was saved, when %s is typed %s that (GRE-2572)",
    async (box, first, second, when, restored) => {
      const { fetchMock: inner, now, saves, change, answer, waiting: saving } = replacing();
      const { fetchMock, hold, release, waiting } = slowReads(inner);
      renderAt(fetchMock);
      await edit(box, first);
      await waitFor(() => expect(saving()).toBe(1));
      if (when === "before") await edit(box, second);
      hold();
      answer();
      // The core has saved the first value and its answer says so. The read after it finds this.
      change(restored);
      const theirs = { ...now };
      await waitFor(() => expect(waiting()).toBe(1));
      if (when === "after") await edit(box, second);
      await act(async () => release());
      await refusal();
      await act(() => new Promise((done) => setTimeout(done, 50)));
      expect(saves).toHaveLength(1);
      expect(now).toEqual(theirs);
      expect(field(box).value).toBe(second);
      fireEvent.keyDown(field(box), { key: "Enter" });
      await screen.findByText(/^Saved to the draft/);
      expect(saves).toHaveLength(2);
      expect(String(box === GEARS ? now.gear : now.customer)).toBe(second);
    },
  );

  it.each([
    [GEARS, ["7", "8"], ["Customer", "Acme2"], { gear: 6 }, { gear: 7 }],
    ["Customer", ["Acme2", "Acme3"], [GEARS, "7"], { customer: "Beta" }, { customer: "Acme2" }],
  ])(
    "sends no %s over its own saved value once a read showed another one in between (GRE-2572)",
    async (box, [first, second], [other, value], replacement, again) => {
      const { fetchMock: inner, now, saves, change, answer, waiting } = replacing();
      // The other field's save works, and then another window sets the first value again.
      const fetchMock = vi.fn((path: string, init?: RequestInit) => {
        const before = saves.length;
        const response = inner(path, init);
        if (before === 1 && saves.length === 2) change(again);
        return response;
      }) as unknown as typeof inner;
      renderAt(fetchMock);
      await edit(box, first!);
      await waitFor(() => expect(waiting()).toBe(1));
      await edit(other!, value!);
      await edit(box, second!);
      answer();
      change(replacement);
      await refusal();
      await act(() => new Promise((done) => setTimeout(done, 50)));
      expect(saves).toHaveLength(2);
      expect(String(box === GEARS ? now.gear : now.customer)).toBe(first);
      expect(field(box).value).toBe(second);
    },
  );

  it("names a refused quantity while a later save is still running (GRE-2572)", async () => {
    const { fetchMock: inner, saves, change, answer, waiting: saving } = replacing();
    const { fetchMock, hold, release } = slowReads(inner);
    renderAt(fetchMock);
    await edit(GEARS, "7");
    await waitFor(() => expect(saving()).toBe(1));
    await edit("Customer", "Acme2");
    change({ gear: 6 });
    hold();
    answer();
    await screen.findByText(/^Saving to the draft\. Not saved: .*quantity: 7\.$/);
    release();
    // Customer waited behind it, so it is not sent either.
    await screen.findByText(
      /^Not saved: The draft changed .+ Not saved: .*quantity: 7; Customer: Acme2\.$/,
    );
    expect(saves).toHaveLength(1);
  });

  it("does not send a quantity over one that came with the answer to the save before (GRE-2572)", async () => {
    const { fetchMock: inner, now, saves, change, answer, waiting: saving } = replacing();
    const { fetchMock: slow, hold, release, waiting } = slowReads(inner);
    // The answer has the draft as it is when it leaves, which is after another window's save.
    const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
      const response = await slow(path, init);
      if (path !== SAVE || saves.length !== 1) return response;
      const saved = await response.json();
      change({ gear: 6 });
      return json({ ...saved, workspace: await (await inner("/api/v2/plans/2/drafts/9")).json() });
    }) as unknown as typeof inner;
    renderAt(fetchMock);
    await edit(GEARS, "7");
    await waitFor(() => expect(saving()).toBe(1));
    hold();
    answer();
    await waitFor(() => expect(waiting()).toBe(1));
    expect(field(GEARS).value).toBe("7");
    await edit(GEARS, "8");
    await act(async () => release());
    await refusal();
    expect(saves).toHaveLength(1);
    expect(now.gear).toBe(6);
    expect(field(GEARS).value).toBe("8");
  });

  it.each([
    ["Customer", "Acme2", "Acme3", { customer: "Beta" }, { customer: "Acme2" }],
    ["Customer", "Acme2", "Acme3", { customer: "Beta" }, { customer: "Acme" }],
    [GEARS, "7", "8", { gear: 6 }, { gear: 7 }],
    [GEARS, "7", "8", { gear: 6 }, { gear: 4 }],
  ])(
    "sends no waiting %s over a value that a read from before the save saw replaced (GRE-2572)",
    async (box, first, second, replacement, again) => {
      const { fetchMock: inner, now, saves, change, late } = lateAnswer();
      let list: { go?: () => void } | null = null;
      const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
        const isList = path.endsWith("/drafts") && !init?.method;
        const response = await inner(path, init);
        const held = list;
        if (isList && held && !held.go) await new Promise<void>((done) => (held.go = done));
        return response;
      }) as unknown as typeof inner;
      const queryClient = renderAt(fetchMock);
      await screen.findByDisplayValue("Acme");
      const slow: { go?: () => void } = {};
      list = slow;
      act(() => void queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
      await waitFor(() => expect(slow.go).toBeTruthy());
      await edit(box, first);
      await waitFor(() => expect(late.arrive).toBeTruthy());
      await edit(box, second);
      change(replacement);
      // Its other requests go out only now, and find the other window's value.
      await act(async () => slow.go!());
      await act(() => new Promise((done) => setTimeout(done, 20)));
      expect(queryClient.isFetching({ queryKey: ["core", "plan", 2] })).toBe(0);
      change(again);
      const theirs = { ...now };
      late.arrive!();
      await refusal();
      await act(() => new Promise((done) => setTimeout(done, 50)));
      expect(saves).toHaveLength(1);
      expect(now).toEqual(theirs);
      expect(field(box).value).toBe(second);
    },
  );

  it.each([
    ["Customer", "Acme2", "Acme3"],
    [GEARS, "7", "8"],
  ])(
    "sends every quick edit of %s when a read from before the save comes before its answer",
    async (box, first, second) => {
      const { fetchMock: inner, now, saves, answer, waiting: saving } = replacing();
      const { fetchMock, hold, release, waiting } = slowReads(inner);
      const queryClient = renderAt(fetchMock);
      await screen.findByDisplayValue("Acme");
      hold();
      act(() => void queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
      await waitFor(() => expect(waiting()).toBe(1));
      await edit(box, first);
      await waitFor(() => expect(saving()).toBe(1));
      await edit(box, second);
      await act(async () => release());
      await act(() => new Promise((done) => setTimeout(done, 20)));
      answer();
      await screen.findByText(/^Saved to the draft/);
      expect(saves).toHaveLength(2);
      expect(String(box === GEARS ? now.gear : now.customer)).toBe(second);
    },
  );

  it("names the field of a single refusal in the status line (GRE-2572)", async () => {
    const { fetchMock, change, answer, waiting } = replacing();
    renderAt(fetchMock);
    await edit("Customer", "Acme2");
    await waitFor(() => expect(waiting()).toBe(1));
    change({ customer: "Beta" });
    answer();
    await screen.findByText(/^Not saved: .+ Not saved: Customer: Acme2\.$/);
  });

  it.each([
    ["online", true],
    ["offline for a moment", false],
  ])(
    "saves an edit that waits for a refresh when a cancelled Accept fails during it, %s (GRE-2573)",
    async (_, online) => {
      const { fetchMock: inner, now, saves, answer, waiting: saving } = replacing();
      const { fetchMock: slow, hold, release, waiting } = slowReads(inner);
      let fail: (() => void) | undefined;
      const fetchMock = vi.fn((path: string, init?: RequestInit) =>
        path === "/api/v2/plans/2/drafts/9/apply"
          ? new Promise<Response>((_, lose) => (fail = () => lose(new TypeError("lost"))))
          : slow(path, init),
      ) as unknown as typeof inner;
      renderAt(fetchMock);
      const gate = await openGate();
      const accept = within(gate).getByRole("button", { name: "Accept" });
      await waitFor(() => expect(accept.getAttribute("aria-disabled")).toBeNull());
      fireEvent.click(accept);
      await waitFor(() => expect(fail).toBeTruthy());
      fireEvent.click(within(gate).getByRole("button", { name: "Cancel" }));
      await edit(GEARS, "7");
      await waitFor(() => expect(saving()).toBe(1));
      await edit("Customer", "Acme2");
      hold();
      answer();
      await waitFor(() => expect(waiting()).toBe(1));
      onlineManager.setOnline(online);
      try {
        await act(async () => fail!());
        await act(() => new Promise((done) => setTimeout(done, 20)));
        // The read that Customer waits for goes on. The tab's own refresh runs beside it.
        expect(waiting()).toBe(2);
        await act(async () => release());
      } finally {
        act(() => onlineManager.setOnline(true));
      }
      await waitFor(() => expect(saves).toHaveLength(2));
      await screen.findByText(/^Saved to the draft/);
      expect([now.gear, now.customer]).toEqual([7, "Acme2"]);
    },
  );

  it.each([
    ["the network", false],
    ["the window", false],
    ["the network, and an Accept fails after that", true],
    ["the window, and an Accept fails after that", true],
  ])(
    "does not send an edit that waits for a refresh which failed without %s, until Enter (GRE-2573, GRE-2544)",
    async (away, hasAccept) => {
      const { fetchMock: inner, now, saves, answer, waiting: saving } = replacing();
      let isDown = false;
      let fail: (() => void) | undefined;
      const fetchMock = vi.fn((path: string, init?: RequestInit) => {
        if (path === "/api/v2/plans/2/drafts/9/apply")
          return new Promise<Response>((_, lose) => (fail = () => lose(new TypeError("lost"))));
        if (isDown && !init?.method) return Promise.reject(new TypeError("Failed to fetch"));
        return inner(path, init);
      }) as unknown as typeof inner;
      const manager = away.startsWith("the network")
        ? { leave: () => onlineManager.setOnline(false), back: () => onlineManager.setOnline(true) }
        : {
            leave: () => focusManager.setFocused(false),
            back: () => focusManager.setFocused(true),
          };
      renderAt(fetchMock);
      try {
        if (hasAccept) {
          const gate = await openGate();
          const accept = within(gate).getByRole("button", { name: "Accept" });
          await waitFor(() => expect(accept.getAttribute("aria-disabled")).toBeNull());
          fireEvent.click(accept);
          await waitFor(() => expect(fail).toBeTruthy());
          fireEvent.click(within(gate).getByRole("button", { name: "Cancel" }));
        }
        await edit(GEARS, "7");
        await waitFor(() => expect(saving()).toBe(1));
        await edit("Customer", "Acme2");
        isDown = true;
        act(manager.leave);
        await act(async () => answer());
        // The first save landed. What the Plan holds now is not known, so nothing else goes out.
        await screen.findByText(/Not saved: Customer: Acme2\./);
        expect(field("Customer").readOnly).toBe(true);
        isDown = false;
        act(manager.back);
        await act(async () => fail?.());
        await waitFor(() => expect(field("Customer").readOnly).toBe(false), { timeout: 3000 });
        expect(saves).toHaveLength(1);
        expect(field("Customer").value).toBe("Acme2");
        fireEvent.keyDown(field("Customer"), { key: "Enter" });
        await waitFor(() => expect(now).toMatchObject({ gear: 7, customer: "Acme2" }));
      } finally {
        act(() => {
          onlineManager.setOnline(true);
          focusManager.setFocused(undefined);
        });
      }
    },
  );

  it("shows no draft as open that the gate knows to be accepted, after a refresh from before that (GRE-2573)", async () => {
    let isUsed = false;
    const { fetchMock: inner } = replacing();
    const { fetchMock, hold, release, waiting } = slowReads(
      vi.fn((path: string, init?: RequestInit) => {
        if (isUsed && path === "/api/v2/plans/2/drafts")
          return Promise.resolve(json({ profile_id: 2, drafts: [] }));
        if (isUsed && path.endsWith("/accept-preview"))
          return Promise.resolve(problem(409, "already_applied"));
        return inner(path, init);
      }) as unknown as typeof inner,
    );
    const queryClient = renderAt(fetchMock);
    await screen.findByDisplayValue("Acme");
    hold();
    act(() => void queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
    await waitFor(() => expect(waiting()).toBe(1));
    // Accepted in another window.
    isUsed = true;
    const gate = await openGate();
    await within(gate).findByText(/^This draft was accepted\./);
    fireEvent.click(within(gate).getByRole("button", { name: "Cancel" }));
    await act(async () => release());
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "Review and accept" })).toBeNull(),
    );
  });

  it("does not send a customer over one that came while another save kept it off the screen", async () => {
    const { fetchMock, now, saves, change, answer, waiting } = replacing();
    const queryClient = renderAt(fetchMock);
    await edit(GEARS, "7");
    await waitFor(() => expect(waiting()).toBe(1));
    change({ customer: "Beta" });
    await act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
    expect(field("Customer").value).toBe("Acme");
    await edit("Customer", "Acme2");
    answer();
    await refusal();
    expect(saves).toHaveLength(1);
    expect(now).toMatchObject({ customer: "Beta", gear: 7 });
    expect(field("Customer").value).toBe("Acme2");
  });

  it.each([
    ["typed again", "Acme3", "Acme3"],
    ["sent again with Enter", null, "Acme2"],
  ])("does not send a refused customer %s before the page said so", async (_, text, kept) => {
    const { fetchMock: inner, now, change, answer, waiting } = replacing();
    let land: (() => void) | undefined;
    const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
      if (String(init?.body).includes('"value":8')) await new Promise<void>((go) => (land = go));
      return inner(path, init);
    }) as unknown as typeof inner;
    renderAt(fetchMock);
    await edit(GEARS, "7");
    await waitFor(() => expect(waiting()).toBe(1));
    await edit("Customer", "Acme2");
    await edit(GEARS, "8");
    change({ customer: "Beta" });
    answer();
    await waitFor(() => expect(land).toBeTruthy());
    // The page says only that it is saving.
    if (text) await edit("Customer", text);
    else fireEvent.keyDown(field("Customer"), { key: "Enter" });
    land!();
    await refusal();
    expect(field("Customer").value).toBe(kept);
    expect(now).toMatchObject({ customer: "Beta", gear: 8 });
    fireEvent.keyDown(field("Customer"), { key: "Enter" });
    await waitFor(() => expect(now.customer).toBe(kept));
  });

  it.each([
    ["Customer", "before", "Acme2", "Acme3"],
    ["Customer", "after", "Acme2", "Acme3"],
    [GEARS, "before", "7", "8"],
    [GEARS, "after", "7", "8"],
  ])(
    "sends every quick edit of %s when the Plan is read just %s the first one lands",
    async (box, when, first, second) => {
      const { late, ...core } = when === "after" ? lateAnswer() : { ...replacing(), late: null };
      const queryClient = renderAt(core.fetchMock);
      await edit(box, first);
      await waitFor(() => expect(late ? late.arrive : core.waiting()).toBeTruthy());
      await edit(box, second);
      await act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
      if (late) late.arrive!();
      else core.answer();
      await screen.findByText(/^Saved to the draft/);
      expect(core.saves).toHaveLength(2);
      expect(String(box === GEARS ? core.now.gear : core.now.customer)).toBe(second);
    },
  );

  it.each([
    ["has another value", { customer: "Beta" }],
    ["has another change", { gear: 6 }],
    // Its Sources can be newer, which the Plan tab does not show.
    ["looks as it was accepted", {}],
  ])(
    "does not send what was being typed at an Accept to another window's draft that %s (GRE-2561)",
    async (_, theirs) => {
      const { fetchMock: inner, now, saves, change, answer } = replacing();
      answer();
      let land: (() => void) | undefined;
      let accepted = false;
      const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
        if (path.endsWith("/apply")) {
          await new Promise<void>((done) => (land = done));
          return json(RECEIPT);
        }
        const response = await inner(path, init);
        if (!accepted || init?.method || !/\/(header|17)$/.test(path)) return response;
        const read = await response.json();
        if (path.endsWith("/header")) {
          return json({ ...read, build: { ...BUILD, name: "Bracket kit v2", customer: "Acme" } });
        }
        const after = read.parts[1];
        const change = {
          before: { ...after, revision_part_id: 12 },
          after,
          fields: ["quantity_override"],
        };
        return json(
          "gear" in theirs ? { ...read, diff: { ...read.diff, changed: [change] } } : read,
        );
      }) as unknown as typeof inner;
      renderAt(fetchMock);
      const gate = await openGate();
      const accept = within(gate).getByRole("button", { name: "Accept" });
      await waitFor(() => expect(accept.getAttribute("aria-disabled")).toBeNull());
      fireEvent.click(accept);
      await waitFor(() => expect(land).toBeTruthy());
      fireEvent.click(within(gate).getByRole("button", { name: "Cancel" }));
      const customer = field("Customer");
      act(() => customer.focus());
      fireEvent.change(customer, { target: { value: "Acme2" } });
      accepted = true;
      change({ draftId: 17, ...theirs });
      const before = now.customer;
      await act(async () => land!());
      await screen.findByText(/^Accepted\./);
      await act(() => new Promise((done) => setTimeout(done, 50)));
      act(() => customer.blur());
      await refusal();
      expect(saves).toEqual([]);
      expect(now.customer).toBe(before);
      expect(customer.value).toBe("Acme2");
      // The user has seen that it is not saved, so Enter sends it.
      fireEvent.keyDown(customer, { key: "Enter" });
      await waitFor(() => expect(now.customer).toBe("Acme2"));
    },
  );

  it("sends what was typed in another window's draft that was on screen when an Accept landed", async () => {
    const { fetchMock: inner, now, saves, change, answer } = replacing();
    answer();
    let land: (() => void) | undefined;
    const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
      if (!path.endsWith("/apply")) return inner(path, init);
      await new Promise<void>((done) => (land = done));
      return json(RECEIPT);
    }) as unknown as typeof inner;
    const queryClient = renderAt(fetchMock);
    const gate = await openGate();
    const accept = within(gate).getByRole("button", { name: "Accept" });
    await waitFor(() => expect(accept.getAttribute("aria-disabled")).toBeNull());
    fireEvent.click(accept);
    await waitFor(() => expect(land).toBeTruthy());
    fireEvent.click(within(gate).getByRole("button", { name: "Cancel" }));
    change({ draftId: 17, customer: "Beta" });
    await act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
    await screen.findByDisplayValue("Beta");
    const customer = field("Customer");
    act(() => customer.focus());
    fireEvent.change(customer, { target: { value: "Acme2" } });
    await act(async () => land!());
    await screen.findByText(/^Accepted\./);
    act(() => customer.blur());
    await screen.findByText(/^Saved to the draft/);
    expect(saves).toEqual([{ draftId: 17, value: "Acme2" }]);
    expect(now.customer).toBe("Acme2");
  });

  it("does not claim a quantity is missing from an accepted Plan that it cannot show", async () => {
    const { fetchMock, held } = shared();
    const { router } = renderRouted(fetchMock);
    await edit(GEARS, "7");
    await refusal();
    await leave();
    // Another window saves the same quantity and accepts it.
    Object.assign(held, { gear: 7, version: 2, open: false });
    await comeBack(router);
    expect(listed(notes()!)).toEqual(["stl/gear.stl quantity: 7"]);
    within(notes()!).getByText(/cannot tell whether the accepted Plan holds them\. Start a draft/);
    // A draft of that Plan shows that it does.
    held.open = true;
    fireEvent.click(await screen.findByRole("button", { name: "Start a draft" }));
    await waitFor(() => expect(notes()).toBeNull());
  });

  it("sends no refused edit to the next draft when the user only passes through a field", async () => {
    let land: (() => void) | undefined;
    const { fetchMock: inner } = shared();
    const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
      if (path.endsWith("/apply")) await new Promise<void>((done) => (land = done));
      return inner(path, init);
    }) as unknown as typeof inner;
    renderAt(fetchMock);
    await edit("Customer", "Acme2");
    await refusal();
    const gate = await openGate();
    fireEvent.click(await within(gate).findByRole("checkbox", { name: "Go on without them" }));
    const accept = within(gate).getByRole("button", { name: "Accept" });
    await waitFor(() => expect(accept.getAttribute("aria-disabled")).toBeNull());
    fireEvent.click(accept);
    await waitFor(() => expect(land).toBeTruthy());
    fireEvent.click(within(gate).getByRole("button", { name: "Cancel" }));
    act(() => field("Name").focus());
    await act(async () => land!());
    await screen.findByText(/^Accepted\./);
    await screen.findByRole("button", { name: "Start a draft" });
    const sent = writes(fetchMock).length;
    act(() => field("Customer").focus());
    act(() => field("Order number").focus());
    await act(() => new Promise((done) => setTimeout(done, 50)));
    expect(writes(fetchMock)).toHaveLength(sent);
    expect(field("Customer").value).toBe("Acme2");
    // The page still says that it is not saved.
    await refusal();
  });

  it("sends no refused edit again when the user leaves another field, whatever came since", async () => {
    const { fetchMock, now, saves, change, answer, waiting } = replacing();
    const queryClient = renderAt(fetchMock);
    await edit(GEARS, "7");
    await waitFor(() => expect(waiting()).toBe(1));
    await edit("Customer", "Acme2");
    change({ gear: 6, customer: "Beta" });
    answer();
    await screen.findByText(/^Not saved: /);
    change({ customer: "Gamma" });
    await act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
    for (const box of ["Name", "Customer", GEARS]) {
      fireEvent.focus(field(box));
      fireEvent.blur(field(box));
    }
    await act(() => new Promise((done) => setTimeout(done, 50)));
    expect(saves).toHaveLength(1);
    expect(now.customer).toBe("Gamma");
    expect(field("Customer").value).toBe("Acme2");
  });

  it("names what was being typed in a Part's row when another draft took its place", async () => {
    const { fetchMock, saves, change, answer } = replacing();
    answer();
    const queryClient = renderAt(fetchMock);
    await screen.findByRole("textbox", { name: GEARS });
    fireEvent.change(field(GEARS), { target: { value: "7" } });
    change({ draftId: 17, gear: 6 });
    await act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
    await waitFor(() => expect(notes()).toBeTruthy());
    expect(listed(notes()!)).toEqual(["stl/gear.stl quantity: 7"]);
    expect(field(GEARS).value).toBe("6");
    fireEvent.keyDown(field(GEARS), { key: "Enter" });
    await act(() => new Promise((done) => setTimeout(done, 50)));
    expect(saves).toEqual([]);
  });

  it("still names an edit that was not sent once a later one is saved", async () => {
    const { fetchMock, now, change, answer, waiting } = replacing();
    renderAt(fetchMock);
    await edit(GEARS, "7");
    await waitFor(() => expect(waiting()).toBe(1));
    await edit("Customer", "Acme2");
    await edit(GEARS, "8");
    change({ customer: "Beta" });
    answer();
    await screen.findByText("Not saved: Customer: Acme2. Enter again what you still need.");
    expect(now).toMatchObject({ gear: 8, customer: "Beta" });
  });

  it("does not send 8 over a 7 that another window saved while this one's 7 was refused", async () => {
    const { fetchMock, now, saves, change, answer, waiting } = replacing();
    renderAt(fetchMock);
    await edit(GEARS, "7");
    await waitFor(() => expect(waiting()).toBe(1));
    await edit(GEARS, "8");
    change({ gear: 7 });
    answer();
    await screen.findByText(/^Not saved: /);
    await act(() => new Promise((done) => setTimeout(done, 50)));
    expect(saves).toHaveLength(1);
    expect(now.gear).toBe(7);
  });

  it.each([
    ["Customer", "Acme2", "another draft", { draftId: 17, customer: "Beta" }],
    ["Customer", "Acme2", "a newer value", { customer: "Beta" }],
    [GEARS, "7", "a newer value", { gear: 6 }],
  ])(
    "does not send %s %s over %s that came while it was typed",
    async (box, value, _, elsewhere) => {
      const { fetchMock, now, saves, change, answer } = replacing();
      answer();
      const queryClient = renderAt(fetchMock);
      const input = await screen.findByRole<HTMLInputElement>("textbox", { name: box });
      fireEvent.change(input, { target: { value: value.slice(0, -2) || "1" } });
      change(elsewhere);
      await act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
      fireEvent.change(field(box), { target: { value } });
      fireEvent.blur(field(box));
      await screen.findByText(/^Not saved: /);
      expect(saves).toEqual([]);
      expect(now).toMatchObject(elsewhere);
      // The page has said so by now, so Enter is the user's choice.
      fireEvent.keyDown(field(box), { key: "Enter" });
      await screen.findByText(/^Saved to the draft/);
      expect(saves).toHaveLength(1);
    },
  );

  it.each([
    ["Customer", "Acme2", "Acme", "Beta"],
    [GEARS, "7", "4", "6"],
  ])(
    "keeps what was set back in %s once the Plan can be read and holds another value",
    async (box, value, old, others) => {
      const { fetchMock, held } = shared();
      const queryClient = renderAt(fetchMock);
      await screen.findByRole("textbox", { name: box });
      Object.assign(held, { customer: "Beta", gear: 6, version: 2, failing: true });
      await edit(box, value);
      await refusal();
      await waitFor(() => expect(screen.queryByText("Saving to the draft")).toBeNull());
      await edit(box, old);
      held.failing = false;
      const read = () =>
        act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
      await read();
      expect(field(box).value).toBe(old);
      await refusal();
      // The other window takes the old value too, so nothing is left to save.
      Object.assign(held, { customer: "Acme", gear: 4, version: 3 });
      await read();
      await waitFor(() => expect(screen.queryByText(/^Not saved/)).toBeNull());
      Object.assign(held, { customer: "Beta", gear: 6, version: 4 });
      await read();
      await waitFor(() => expect(field(box).value).toBe(others));
    },
  );

  it("names a customer set back on return, before the Plan has been read since its refusal", async () => {
    const { fetchMock, held, reads, hold, release } = shared();
    const { router } = renderRouted(fetchMock);
    await screen.findByRole("textbox", { name: "Customer" });
    hold();
    await edit("Customer", "Acme2");
    await waitFor(() => expect(reads.length).toBeGreaterThan(0));
    await leave();
    Object.assign(held, { customer: "Beta", version: 2 });
    await comeBack(router);
    fireEvent.change(field("Customer"), { target: { value: "Acm" } });
    await edit("Customer", "Acme");
    await release();
    const gate = await openGate();
    expect(listed(await within(gate).findByRole("alert"))).toEqual(["Customer: Acme"]);
  });

  it("does not name a quantity after an Accept that published it", async () => {
    const { fetchMock, held } = shared();
    renderAt(fetchMock);
    // Another window saves the 7 that this one shows and has not sent yet.
    const input = await screen.findByRole<HTMLInputElement>("textbox", { name: GEARS });
    fireEvent.change(input, { target: { value: "7" } });
    Object.assign(held, { gear: 7, version: 2 });
    await edit("Customer", "Acme2");
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
    await refusal();
    const gate = await openGate();
    expect(listed(await within(gate).findByRole("alert"))).toEqual(["Customer: Acme2"]);
    fireEvent.click(within(gate).getByRole("checkbox", { name: "Go on without them" }));
    const accept = within(gate).getByRole("button", { name: "Accept" });
    await waitFor(() => expect(accept.getAttribute("aria-disabled")).toBeNull());
    fireEvent.click(accept);
    await screen.findByRole("button", { name: "Start a draft" });
    expect(listed(notes()!)).toEqual(["Customer: Acme2"]);
  });

  /** A core that saves quantities and answers each save only when told to. */
  const saving = () => {
    const answers: ((response: Response) => void)[] = [];
    const fetchMock = refusing((path) =>
      path === SAVE ? new Promise<Response>((answer) => answers.push(answer)) : undefined,
    );
    const saved = (value: number) =>
      json({
        receipt: {
          profile_id: 2,
          draft_id: 9,
          reconciliation_id: 1,
          snapshot_digest: DIGEST,
          saved_at: "2026-11-07T00:00:00.000Z",
        },
        workspace: overridden(value),
      });
    return { fetchMock, answers, saved };
  };

  it("lets a note go once the field is saved, however the value was typed", async () => {
    const { fetchMock, answers, saved } = saving();
    const { router } = renderRouted(fetchMock);
    await edit(BRACKETS, "07");
    await waitFor(() => expect(answers).toHaveLength(1));
    answers[0]!(problem(409, "draft_changed"));
    await refusal();
    await leave();
    await comeBack(router);
    expect(listed(notes()!)).toHaveLength(1);
    await edit(BRACKETS, "07");
    await waitFor(() => expect(answers).toHaveLength(2));
    answers[1]!(saved(7));
    await screen.findByText(/^Saved to the draft/);
    await leave();
    await comeBack(router);
    expect(notes()).toBeNull();
    expect(within(await openGate()).queryByRole("alert")).toBeNull();
  });

  it("keeps the last text typed when an earlier save of the field lands after the user left", async () => {
    const { fetchMock, answers, saved } = saving();
    const { router } = renderRouted(fetchMock);
    await edit(BRACKETS, "5");
    await waitFor(() => expect(answers).toHaveLength(1));
    fireEvent.change(await screen.findByRole("textbox", { name: BRACKETS }), {
      target: { value: "7" },
    });
    await leave();
    answers[0]!(saved(5));
    await act(() => new Promise((done) => setTimeout(done, 50)));
    await comeBack(router);
    expect(listed(notes()!)).toEqual([BRACKET]);
  });

  it("keeps the note of a Part when the Part of another layer at its path is saved", async () => {
    const { fetchMock, answers, saved } = saving();
    let layer = "base:Kit";
    const layered = vi.fn(async (path: string, init?: RequestInit) => {
      const answer = await fetchMock(path, init);
      if (layer === "base:Kit" || path !== "/api/v2/plans/2/drafts/9") return answer;
      const draft = (await answer.json()) as DraftWorkspace;
      const parts = draft.parts.map((part) => ({ ...part, source_layer: layer }));
      return json({ ...draft, parts });
    }) as typeof fetchMock;
    const { router } = renderRouted(layered);
    await edit(BRACKETS, "7");
    await waitFor(() => expect(answers).toHaveLength(1));
    answers[0]!(problem(409, "draft_changed"));
    await refusal();
    await leave();
    layer = "overlay:Mod";
    await comeBack(router);
    await screen.findAllByText("overlay:Mod");
    await edit(BRACKETS, "7");
    await waitFor(() => expect(answers).toHaveLength(2));
    answers[1]!(saved(7));
    await act(() => new Promise((done) => setTimeout(done, 50)));
    expect(listed(notes()!)).toEqual([BRACKET]);
  });

  it("sends no edit from before an Accept to the next draft, also when it lands after Cancel", async () => {
    let land!: () => void;
    const fetchMock = refusing((path) =>
      path.endsWith("/apply")
        ? new Promise<Response>((done) => (land = () => done(json(RECEIPT))))
        : undefined,
    );
    renderAt(fetchMock);
    await edit("Name", "Bracket kit v3");
    await refusal();
    const gate = await openGate();
    fireEvent.click(await within(gate).findByRole("checkbox", { name: "Go on without them" }));
    const accept = within(gate).getByRole("button", { name: "Accept" });
    await waitFor(() => expect(accept.getAttribute("aria-disabled")).toBeNull());
    fireEvent.click(accept);
    await waitFor(() => expect(land).toBeTruthy());
    fireEvent.click(within(gate).getByRole("button", { name: "Cancel" }));
    await act(async () => land());
    await screen.findByText(/^Accepted\./);
    expect(listed(notes()!)).toEqual([NAME]);
    const sent = writes(fetchMock).length;
    fireEvent.blur(field("Name"));
    fireEvent.blur(field("Customer"));
    await act(() => new Promise((done) => setTimeout(done, 50)));
    expect(writes(fetchMock)).toHaveLength(sent);
  });

  it("names what was typed for a Part that a replaced draft no longer shows", async () => {
    const other = { ...DRAFT, draft_id: 17, snapshot_digest: "b".repeat(64) };
    const inner = refusing();
    let replaced = false;
    const fetchMock = vi.fn((path: string, init?: RequestInit) => {
      if (!replaced || init?.method) return inner(path, init);
      if (path === "/api/v2/plans/2/drafts") {
        return Promise.resolve(json({ profile_id: 2, drafts: [other] }));
      }
      if (path.endsWith("/17/header")) {
        return Promise.resolve(json({ ...draftHeader(1), draft_id: 17 }));
      }
      if (path.endsWith("/17")) {
        return Promise.resolve(
          json({ ...workspace(other), parts: [part(31, "renamed.stl", true, null)] }),
        );
      }
      return inner(path, init);
    }) as typeof inner;
    const { queryClient } = renderRouted(fetchMock);
    await edit(BRACKETS, "7");
    await refusal();
    expect(notes()).toBeNull();
    replaced = true;
    await act(() => queryClient.invalidateQueries({ queryKey: ["core", "plan", 2] }));
    await screen.findByRole("textbox", { name: /^Quantity of renamed/ });
    expect(listed(notes()!)).toEqual([BRACKET]);
  });

  it.each([
    ["a header field", "Name", "Bracket kit v3", "Bracket kit v2"],
    ["a quantity", BRACKETS, "7", ""],
  ])("drops the refusal of %s once it holds its saved value again", async (_, box, value, back) => {
    const fetchMock = refusing();
    renderAt(fetchMock);
    await edit(box, value);
    await refusal();
    await edit(box, back);
    await waitFor(() => expect(screen.queryByText(/^Not saved: /)).toBeNull());
    expect(writes(fetchMock)).toHaveLength(1);
    expect(within(await openGate()).queryByRole("alert")).toBeNull();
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

    await screen.findByText(
      /^Not saved: The draft changed .+ Not saved: stl\/bracket\.stl quantity: 5; stl\/bracket\.stl: Exclude\.$/,
    );
    // The lost save committed once, so the box keeps it. The click behind the refusal did not go out.
    expect(commits).toHaveLength(1);
    expect(gearBox.checked).toBe(true);
    expect(bracketBox.checked).toBe(true);
    // The refused quantity stays typed, and Enter sends it again against the newer draft.
    expect(quantity.value).toBe("5");
    fireEvent.keyDown(quantity, { key: "Enter" });
    await waitFor(() => expect(commits).toHaveLength(2));
    fireEvent.click(bracketBox);
    await waitFor(() => expect(commits).toHaveLength(3));
    await screen.findByText("Saved to the draft. The Build changes only when you accept.");

    const sent = writes(fetchMock);
    // Only draft autosave: no publishing Save, Accept, abandon or recompute.
    expect(sent.every((w) => w.path === "/api/v2/plans/2/drafts/save")).toBe(true);
    const [lost, resend, refused, again, toggle] = sent;
    expect(sent).toHaveLength(5);
    expect(resend).toEqual(lost);
    expect(refused!.key).not.toBe(lost!.key);
    expect(again!.key).not.toBe(refused!.key);
    expect(commits).toEqual([lost!.key, again!.key, toggle!.key]);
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
      [{ kind: "set_quantity_override", target: target("bracket.stl"), value: 5 }],
      [{ kind: "set_included", target: target("bracket.stl"), value: false }],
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

  it("keeps a refused header field when another window saved the same field, and Enter sends it", async () => {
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
    fireEvent.keyDown(name, { key: "Enter" });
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
    fireEvent.keyDown(customer, { key: "Enter" });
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

  it("sends no queued write after a failed refetch, and names it", async () => {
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
    await screen.findByText(
      /^Not saved: The draft changed .+ Not saved: stl\/gear\.stl: Include; stl\/bracket\.stl quantity: 5\./,
    );
    expect(writes(fetchMock)).toHaveLength(1);
    expect(quantity.readOnly).toBe(true);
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
    expect(
      within(gate)
        .getByRole("button", { name: /^Accept$/ })
        .getAttribute("aria-disabled"),
    ).toBe("true");
    expect(servers.first).toEqual(["GET /api/v2/plans/2/drafts/9/accept-preview"]);
    expect(servers.destination).toEqual([]);
  });
});
