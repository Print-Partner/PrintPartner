import type { DraftWorkspace } from "@print-partner/rust-client";
import { focusManager, hashKey, onlineManager } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { routes } from "../routes";
import { NO_DRAFT } from "./planCopy";

const PLAN = "/api/v2/plans/2/drafts";
const json = (body: unknown, status = 200, type = "application/json") =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": type } });
const refused = (code: string) =>
  json(
    { type: "urn:print-partner:problem:conflict", title: "Conflict", status: 409, code },
    409,
    "application/problem+json",
  );
/** The key order of an answer is not the core's to keep. */
const same = (a: unknown, b: unknown) => hashKey([a]) === hashKey([b]);
const lost = () => Promise.reject<Response>(new TypeError("Failed to fetch"));

/**
 * A core for Build 2 that checks a save as Rust does: against the accepted Plan, the open draft and
 * its header version. `answer` can lose an answer, or hold it back.
 */
function planCore({ draftId = null as number | null } = {}) {
  const now = {
    base: { revision_id: 4, plan_version: 3 },
    accepted: {
      name: "Bracket kit",
      order_number: "PO-7",
      customer: null as string | null,
      due_date: null,
    },
    draft: null as null | {
      id: number;
      version: number;
      header: object;
      gear: number | null;
      digest: number;
    },
    /** No request reaches it. */
    down: false,
    /** Only its reads fail. */
    unread: false,
    answer: async (saved: Response) => saved,
  };
  const open = (id: number, header: object = now.accepted) =>
    void (now.draft = { id, version: 1, header, gear: null, digest: 1 });
  if (draftId !== null) open(draftId);
  const identity = () =>
    now.draft && {
      draft_id: now.draft.id,
      state: "open" as const,
      lifecycle_version: 1,
      snapshot_digest: String(now.draft.digest).repeat(64),
      base: now.base,
    };
  const header = () => ({
    draft_id: now.draft!.id,
    build: now.accepted,
    draft: {
      header: now.draft!.header,
      header_version: now.draft!.version,
      updated_at: "2026-12-24T00:00:00.000Z",
    },
  });
  const workspace = () =>
    ({
      profile_id: 2,
      draft: identity(),
      parts: [
        {
          draft_part_id: now.draft!.id * 100,
          base_revision_part_id: 1,
          part_key: "gear.stl",
          filename: "gear.stl",
          relative_path: "stl/gear.stl",
          source_layer: "base:Kit",
          role: "primary",
          quantity_inferred: 2,
          quantity_override: now.draft!.gear,
          quantity_effective: now.draft!.gear ?? 2,
          included: true,
        },
      ],
      diff: { base_is_current: true, added: [], removed: [], changed: [] },
      reconciliation: { kind: "ready", reused_units: 2, new_units: 0, surplus_units: 0 },
    }) as DraftWorkspace;
  const saves: { path: string; key: string | null; body: Record<string, never> }[] = [];
  const save = (path: string, init: RequestInit) => {
    const body = JSON.parse(String(init.body));
    saves.push({ path, key: new Headers(init.headers).get("idempotency-key"), body });
    if (!same(body.expected_base, now.base)) return refused("base_changed");
    if (!same(body.expected_draft, identity())) return refused("draft_changed");
    if (path === `${PLAN}/save`) {
      now.draft!.gear = body.decisions[0].value;
      now.draft!.digest += 1;
      const { snapshot_digest } = identity()!;
      const receipt = {
        profile_id: 2,
        draft_id: now.draft!.id,
        reconciliation_id: 1,
        snapshot_digest,
        saved_at: "2026-12-24T00:00:00.000Z",
      };
      return json({ receipt, workspace: workspace() });
    }
    if (now.draft && body.expected_header_version !== now.draft.version)
      return refused("header_changed");
    if (!now.draft) open(21);
    else now.draft.version += 1;
    now.draft!.header = body.header;
    const receipt = { profile_id: 2, draft_id: now.draft!.id, header: header().draft };
    return json({ receipt, header: header() });
  };
  const read = (path: string) => {
    if (path === PLAN) return json({ profile_id: 2, drafts: now.draft ? [identity()] : [] });
    if (path === `${PLAN}/header`) return json({ build: now.accepted, base: now.base });
    if (path === `${PLAN}/${now.draft?.id}`) return json(workspace());
    if (path === `${PLAN}/${now.draft?.id}/header`) return json(header());
    return json({ type: "about:blank", title: "Not Found", status: 404 }, 404);
  };
  const fetchMock = vi.fn((path: string, init?: RequestInit) => {
    if (now.down) return lost();
    if (path === "/health") return Promise.resolve(json({ ok: true, modules: [] }));
    if (init?.method && init.method !== "GET") return now.answer(save(path, init));
    return now.unread ? lost() : Promise.resolve(read(path));
  });
  return { now, open, saves, fetchMock };
}

function openPlan({ fetchMock }: ReturnType<typeof planCore>) {
  vi.stubGlobal("fetch", fetchMock);
  const router = createMemoryRouter(routes, { initialEntries: ["/builds/2/plan"] });
  const client = createQueryClient();
  const { queries, mutations } = client.getDefaultOptions();
  client.setDefaultOptions({
    queries: { ...queries, retryDelay: 0 },
    mutations: { ...mutations, retryDelay: 0 },
  });
  render(<App router={router} queryClient={client} />);
  return client;
}

const field = (name: string) => screen.getByRole<HTMLInputElement>("textbox", { name });
const GEAR = "Quantity of gear.stl, blank for 2 from the Source";
const edit = async (name: string, value: string) => {
  fireEvent.change(await screen.findByRole("textbox", { name }), { target: { value } });
  fireEvent.blur(field(name));
};
const settled = () => act(() => new Promise((done) => setTimeout(done, 30)));
const readAgain = (client: ReturnType<typeof createQueryClient>) =>
  act(() => client.invalidateQueries({ queryKey: ["core", "plan", 2] }));
/** Holds the answer to the next save until `release`. The core has done it by then. */
const holdAnswer = ({ now }: ReturnType<typeof planCore>) => {
  let release = () => {};
  now.answer = (saved) => new Promise((done) => (release = () => done(saved)));
  return () => {
    now.answer = async (saved) => saved;
    release();
  };
};

afterEach(() => {
  cleanup();
  onlineManager.setOnline(true);
  focusManager.setFocused(undefined);
  vi.unstubAllGlobals();
});

describe("GRE-2544 the Plan tab saves only to the Plan it was read from", () => {
  it("loads and saves at once while the browser reports no network", async () => {
    onlineManager.setOnline(false);
    const core = planCore({ draftId: 9 });
    openPlan(core);
    await edit("Name", "Bracket kit v2");
    await screen.findByText(/^Saved to the draft/);
    await edit(GEAR, "7");
    await waitFor(() => expect(core.saves).toHaveLength(2));
    await waitFor(() => expect(core.now.draft).toMatchObject({ gear: 7 }));
  });

  it("sends nothing on reconnect that was pressed while the core was away", async () => {
    const core = planCore({ draftId: 9 });
    const client = openPlan(core);
    await screen.findByRole("textbox", { name: GEAR });
    core.now.down = true;
    onlineManager.setOnline(false);
    await edit("Name", "Bracket kit v2");
    await edit(GEAR, "7");
    await screen.findByText(
      /^Save not confirmed: .+ Not saved: stl\/gear\.stl quantity: 7\. Save not confirmed: Name: Bracket kit v2\./,
    );
    // Nothing can be typed on a Plan that may not be the core's, and the page says until when.
    expect([field("Name").readOnly, field(GEAR).readOnly]).toEqual([true, true]);
    await screen.findByText(
      /The Plan can be edited again once the core has answered with it\./,
      undefined,
      {
        timeout: 3000,
      },
    );
    core.now.down = false;
    act(() => onlineManager.setOnline(true));
    await readAgain(client);
    await waitFor(() => expect(field("Name").readOnly).toBe(false));
    await settled();
    expect(core.saves).toEqual([]);
    expect([field("Name").value, field(GEAR).value]).toEqual(["Bracket kit v2", "7"]);
    expect(screen.queryByText(/can be edited again/)).toBeNull();
    fireEvent.keyDown(field(GEAR), { key: "Enter" });
    await waitFor(() => expect(core.now.draft).toMatchObject({ gear: 7 }));
    await screen.findByText(
      "Save not confirmed: Name: Bracket kit v2. Enter again what you still need.",
    );
  });

  it("sends nothing once a hidden window is back that the core did not get before", async () => {
    const core = planCore({ draftId: 9 });
    openPlan(core);
    await screen.findByRole("textbox", { name: GEAR });
    core.now.down = true;
    focusManager.setFocused(false);
    await edit(GEAR, "7");
    await screen.findByText(/Save not confirmed: stl\/gear\.stl quantity: 7\./);
    core.now.down = false;
    act(() => focusManager.setFocused(true));
    await waitFor(() => expect(field(GEAR).readOnly).toBe(false));
    await settled();
    expect(core.saves).toEqual([]);
    expect(field(GEAR).value).toBe("7");
  });

  it("does not let a refresh of the hidden Plan hold a save's own read, nor the edits behind it", async () => {
    const core = planCore({ draftId: 9 });
    let lose: (() => void) | null = null;
    let holds = false;
    const { fetchMock } = core;
    core.fetchMock = vi.fn((path: string, init?: RequestInit) => {
      if (!holds || path !== PLAN) return fetchMock(path, init);
      holds = false;
      return new Promise<Response>((_, reject) => (lose = () => reject(new TypeError("lost"))));
    });
    const client = openPlan(core);
    await screen.findByRole("textbox", { name: GEAR });
    const release = holdAnswer(core);
    await edit("Name", "Bracket kit v2");
    await waitFor(() => expect(core.saves).toHaveLength(1));
    await edit(GEAR, "7");
    holds = true;
    act(() => void client.invalidateQueries({ queryKey: ["core", "plan", 2] }));
    await waitFor(() => expect(lose).toBeTruthy());
    focusManager.setFocused(false);
    core.now.unread = true;
    release();
    await screen.findByText(/Not saved: stl\/gear\.stl quantity: 7\./);
    expect(field(GEAR).readOnly).toBe(true);
    core.now.unread = false;
    act(() => focusManager.setFocused(true));
    await waitFor(() => expect(field(GEAR).readOnly).toBe(false), { timeout: 3000 });
    await settled();
    expect(core.saves).toHaveLength(1);
    expect(field(GEAR).value).toBe("7");
  });

  /**
   * Starts a draft with a save during a refresh of the Plan, and holds the two reads that follow:
   * the refresh that takes the place of the first one, and after it the save's own.
   */
  const saveDuringRefresh = async () => {
    const core = planCore();
    const { fetchMock } = core;
    let holds = false;
    const held: { answer: (read: Response) => void; lose: () => void }[] = [];
    core.fetchMock = vi.fn((path: string, init?: RequestInit) =>
      holds && path === PLAN
        ? new Promise<Response>((answer, reject) =>
            held.push({ answer, lose: () => reject(new TypeError("Failed to fetch")) }),
          )
        : fetchMock(path, init),
    );
    const client = openPlan(core);
    await screen.findByText(NO_DRAFT);
    const release = holdAnswer(core);
    await edit("Name", "Bracket kit v2");
    await waitFor(() => expect(core.saves).toHaveLength(1));
    holds = true;
    act(() => void client.invalidateQueries({ queryKey: ["core", "plan", 2] }));
    await waitFor(() => expect(held).toHaveLength(1));
    release();
    await waitFor(() => expect(held).toHaveLength(3));
    holds = false;
    return { core, refresh: held[1]!, own: held[2]!, list: () => fetchMock(PLAN) };
  };

  it("keeps the newer Plan when a refresh that began before it answers last", async () => {
    const { refresh, own, list } = await saveDuringRefresh();
    const saved = await list();
    await act(async () => own.answer(saved));
    await screen.findByText(/^Saved to the draft/);
    expect(screen.queryByText(NO_DRAFT)).toBeNull();
    await act(async () => refresh.answer(json({ profile_id: 2, drafts: [] })));
    await settled();
    expect(screen.queryByText(NO_DRAFT)).toBeNull();
    expect(field("Name").value).toBe("Bracket kit v2");
  });

  it("reads the Plan afresh when a refresh hangs and the save's own read fails", async () => {
    const { own } = await saveDuringRefresh();
    await act(async () => own.lose());
    await waitFor(() => expect(screen.queryByText(NO_DRAFT)).toBeNull(), { timeout: 3000 });
    await waitFor(() => expect(field("Name").readOnly).toBe(false));
    expect(field("Name").value).toBe("Bracket kit v2");
  });

  it("says that a save landed whose answer was lost, once the Plan can be read", async () => {
    const core = planCore({ draftId: 9 });
    core.now.answer = lost;
    const client = openPlan(core);
    await screen.findByRole("textbox", { name: "Name" });
    core.now.unread = true;
    await edit("Name", "Bracket kit v2");
    await screen.findByText(/^Save not confirmed: .+Name: Bracket kit v2\./);
    Object.assign(core.now, { unread: false });
    await readAgain(client);
    await waitFor(() => expect(screen.queryByText(/Save not confirmed/)).toBeNull());
    expect(field("Name").value).toBe("Bracket kit v2");
    expect(new Set(core.saves.map(({ key }) => key)).size).toBe(1);
  });

  it("goes on reading by itself until the core answers", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const core = planCore({ draftId: 9 });
      openPlan(core);
      await screen.findByRole("textbox", { name: "Name" });
      core.now.unread = true;
      await edit("Name", "Bracket kit v2");
      await screen.findByText(/^Saved to the draft/);
      await waitFor(() => expect(field("Name").readOnly).toBe(true));
      // It was saved, so the field does not go back to what an older read held.
      expect(field("Name").value).toBe("Bracket kit v2");
      await act(() => vi.advanceTimersByTimeAsync(6_000));
      expect(field("Name").readOnly).toBe(true);
      core.now.unread = false;
      await act(() => vi.advanceTimersByTimeAsync(6_000));
      await waitFor(() => expect(field("Name").readOnly).toBe(false));
      expect(field("Name").value).toBe("Bracket kit v2");
    } finally {
      vi.useRealTimers();
    }
  });

  it("does not save to a newer accepted Plan when the save that started a draft is retried", async () => {
    const core = planCore();
    openPlan(core);
    await screen.findByText(NO_DRAFT);
    // The answer to the first try is lost. Another window accepts a Plan before the second.
    core.now.answer = async () => {
      core.now.answer = async (saved) => saved;
      Object.assign(core.now, { draft: null, base: { revision_id: 5, plan_version: 4 } });
      core.now.accepted = { ...core.now.accepted, customer: "Beta" };
      return lost();
    };
    await edit("Name", "Bracket kit v2");
    await edit("Order number", "PO-8");
    await screen.findByText(
      /^Not saved: The accepted Plan changed .+ Not saved: Name: Bracket kit v2; Order number: PO-8\.$/,
    );
    await settled();
    expect(core.now.draft).toBeNull();
    // One save, tried twice as it was. The second edit waited behind it.
    expect(core.saves).toHaveLength(2);
    expect(core.saves[1]).toEqual(core.saves[0]);
    expect([field("Name").value, field("Order number").value]).toEqual(["Bracket kit v2", "PO-8"]);
    expect(field("Customer").value).toBe("Beta");
  });

  it("keeps the fields read-only when the draft that Start a draft made cannot be read", async () => {
    const core = planCore();
    const client = openPlan(core);
    core.now.answer = async (saved) => {
      core.now.unread = true;
      return saved;
    };
    fireEvent.click(await screen.findByRole("button", { name: "Start a draft" }));
    await waitFor(() => expect(field("Name").readOnly).toBe(true));
    core.now.unread = false;
    await readAgain(client);
    await waitFor(() => expect(field("Name").readOnly).toBe(false));
    expect(screen.getByRole("textbox", { name: GEAR })).toBeTruthy();
  });

  it("starts no second draft when another window discards the first before it was read", async () => {
    const core = planCore();
    const client = openPlan(core);
    await screen.findByText(NO_DRAFT);
    const release = holdAnswer(core);
    await edit("Name", "Bracket kit v2");
    await waitFor(() => expect(core.saves).toHaveLength(1));
    await edit("Order number", "PO-8");
    core.now.unread = true;
    release();
    await screen.findByText(/Not saved: Order number: PO-8\./);
    Object.assign(core.now, { unread: false, draft: null });
    await readAgain(client);
    await waitFor(() => expect(field("Name").readOnly).toBe(false));
    fireEvent.blur(field("Order number"));
    await settled();
    expect(core.saves).toHaveLength(1);
    expect(core.now.draft).toBeNull();
    expect(field("Order number").value).toBe("PO-8");
    expect(screen.getByText(/Not saved: Order number: PO-8\./)).toBeTruthy();
  });

  it.each([
    ["accepts", { base: { revision_id: 5, plan_version: 4 } }],
    ["discards", {}],
  ])("does not send a waiting edit when another window %s the draft it is for", async (_, to) => {
    const core = planCore();
    openPlan(core);
    await screen.findByText(NO_DRAFT);
    const release = holdAnswer(core);
    await edit("Name", "Bracket kit v2");
    await waitFor(() => expect(core.saves).toHaveLength(1));
    await edit("Order number", "PO-8");
    Object.assign(core.now, { draft: null, ...to });
    release();
    await screen.findByText(/^Not saved: .+ Not saved: Order number: PO-8\.$/);
    expect(core.saves).toHaveLength(1);
    expect(core.now.draft).toBeNull();
    expect(field("Order number").value).toBe("PO-8");
  });

  it("starts no second draft for a value typed before another window discarded the first", async () => {
    const core = planCore();
    openPlan(core);
    await screen.findByText(NO_DRAFT);
    const release = holdAnswer(core);
    await edit("Name", "Bracket kit v2");
    await waitFor(() => expect(core.saves).toHaveLength(1));
    fireEvent.change(field("Order number"), { target: { value: "PO-8" } });
    core.now.draft = null;
    release();
    await screen.findByText(NO_DRAFT);
    await waitFor(() => expect(field("Name").value).toBe("Bracket kit"));
    fireEvent.blur(field("Order number"));
    await screen.findByText(/Not saved: Order number: PO-8\.$/);
    expect(core.saves).toHaveLength(1);
    expect(core.now.draft).toBeNull();
    expect(field("Order number").value).toBe("PO-8");
  });

  it("names what was being typed when a save before it could not be confirmed", async () => {
    const core = planCore({ draftId: 9 });
    const client = openPlan(core);
    await screen.findByRole("textbox", { name: GEAR });
    const release = holdAnswer(core);
    await edit("Name", "Bracket kit v2");
    await waitFor(() => expect(core.saves).toHaveLength(1));
    fireEvent.change(field(GEAR), { target: { value: "7" } });
    fireEvent.change(field("Order number"), { target: { value: "PO-8" } });
    core.now.unread = true;
    release();
    await waitFor(() => expect(field(GEAR).readOnly).toBe(true));
    fireEvent.blur(field(GEAR));
    fireEvent.blur(field("Order number"));
    await screen.findByText(/^Not saved: stl\/gear\.stl quantity: 7; Order number: PO-8\./);
    core.now.unread = false;
    await readAgain(client);
    await waitFor(() => expect(field(GEAR).readOnly).toBe(false));
    fireEvent.blur(field(GEAR));
    await settled();
    expect(core.saves).toHaveLength(1);
    fireEvent.keyDown(field("Order number"), { key: "Enter" });
    await waitFor(() => expect(core.now.draft).toMatchObject({ header: { order_number: "PO-8" } }));
  });
});
