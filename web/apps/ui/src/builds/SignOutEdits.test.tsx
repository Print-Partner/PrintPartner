import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { routes } from "../routes";
import { health, json } from "./sendQueueFake.test-utils";

const DRAFT = {
  draft_id: 9,
  state: "open",
  lifecycle_version: 2,
  snapshot_digest: "d".repeat(64),
  base: { revision_id: 7, plan_version: 3, graph_digest: null },
};
const HEADER = { name: "Bracket kit", order_number: null, customer: null, due_date: null };
const LAPTOP = {
  id: "a".repeat(32),
  device_name: "Laptop",
  user_agent: "Laptop browser",
  provider: "email",
  created_at: "2026-12-01T12:00:00.000Z",
  last_seen_at: "2026-12-01T12:05:00.000Z",
  paired_at: null,
  expires_at: "2026-12-15T12:00:00.000Z",
  current: true,
};
const PLAN = "/api/v2/plans/2";
const reads: Record<string, unknown> = {
  "/health": health("on"),
  "/auth/status": { setup_required: false },
  "/settings/devices": { total: 1, devices: [LAPTOP] },
  [`${PLAN}/drafts`]: { profile_id: 2, drafts: [DRAFT] },
  [`${PLAN}/drafts/header`]: { build: HEADER, base: DRAFT.base },
  [`${PLAN}/drafts/9`]: {
    profile_id: 2,
    draft: DRAFT,
    parts: [],
    diff: { base_is_current: true, added: [], removed: [], changed: [] },
    reconciliation: { kind: "ready", reused_units: 0, new_units: 0, surplus_units: 0 },
  },
  [`${PLAN}/drafts/9/header`]: {
    draft_id: 9,
    build: HEADER,
    draft: { header: HEADER, header_version: 1, updated_at: "2026-11-07T00:00:00.000Z" },
  },
};

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

/** The Plan tab with a Customer that was typed in, whose save the core answers with `save`. */
async function typeCustomer(save: () => Response | Promise<Response>) {
  const writes: string[] = [];
  const fetchMock = vi.fn((path: string, init?: RequestInit) => {
    if (init?.method && init.method !== "GET") {
      writes.push(path);
      if (path === `${PLAN}/drafts/header`) return Promise.resolve(save());
      return Promise.resolve(json(path === "/auth/logout" ? { ok: true } : { success: true }));
    }
    const found = reads[path];
    return Promise.resolve(found ? json(found) : json({ detail: "Not found" }, 404));
  });
  vi.stubGlobal("fetch", fetchMock);
  const router = createMemoryRouter(routes, { initialEntries: ["/builds/2/plan"] });
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({
    queries: { ...queryClient.getDefaultOptions().queries, retry: false },
  });
  render(<App router={router} queryClient={queryClient} />);
  const box = await screen.findByRole<HTMLInputElement>("textbox", { name: "Customer" });
  const type = (value: string) => {
    act(() => box.focus());
    fireEvent.change(box, { target: { value } });
    fireEvent.blur(box);
  };
  type("Acme Tools");
  await waitFor(() => expect(writes).toHaveLength(1));
  return { router, writes, box, type };
}

const refuse = () =>
  json({ type: "about:blank", title: "Bad", status: 400, detail: "Too long" }, 400);
const press = (name: string) => fireEvent.click(screen.getByRole("button", { name }));
const asked = () => screen.getByRole("dialog", { name: "Sign out?" });
const edits = (dialog: HTMLElement) =>
  within(dialog)
    .queryAllByRole("listitem")
    .map(({ textContent }) => textContent);

describe("Signing out with a Plan edit that is not saved", () => {
  it("names a refused edit first; Cancel keeps it, and going on signs out", async () => {
    const { router, writes, box } = await typeCustomer(refuse);
    await screen.findByText(/Too long/);
    press("Sign out");
    expect(edits(asked())).toEqual(["Customer: Acme Tools"]);
    press("Cancel");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(box.value).toBe("Acme Tools");
    expect(writes).toHaveLength(1);
    press("Sign out");
    press("Sign out anyway");
    await waitFor(() => expect(router.state.location.pathname).toBe("/login"));
    expect(writes.slice(1)).toEqual(["/auth/logout"]);
  });

  it("names an edit whose save has no answer, and signs out without waiting for it", async () => {
    const { router, writes } = await typeCustomer(() => new Promise(() => {}));
    press("Sign out");
    expect(edits(asked())).toEqual(["Customer: Acme Tools"]);
    press("Sign out anyway");
    await waitFor(() => expect(router.state.location.pathname).toBe("/login"));
    expect(writes.slice(1)).toEqual(["/auth/logout"]);
  });

  it("says so when the save lands while it asks", async () => {
    const saved = {
      header: { ...HEADER, customer: "Acme Tools" },
      header_version: 2,
      updated_at: "2026-11-08T00:00:00.000Z",
    };
    let land = () => {};
    await typeCustomer(
      () =>
        new Promise((answer) => {
          const receipt = { profile_id: 2, draft_id: 9, header: saved };
          const header = { draft_id: 9, build: HEADER, draft: saved };
          land = () => answer(json({ receipt, header }));
        }),
    );
    press("Sign out");
    expect(edits(asked())).toEqual(["Customer: Acme Tools"]);
    land();
    await within(asked()).findByText("Every edit is saved now.");
    expect(edits(asked())).toEqual([]);
  });

  it("asks nothing once the value is set back", async () => {
    const { router, type } = await typeCustomer(refuse);
    await screen.findByText(/Too long/);
    type("");
    press("Sign out");
    await waitFor(() => expect(router.state.location.pathname).toBe("/login"));
  });

  it("names it before this device is revoked, on another page", async () => {
    const { router, writes } = await typeCustomer(() => new Promise(() => {}));
    fireEvent.click(screen.getByRole("link", { name: "Settings" }));
    fireEvent.click(await screen.findByRole("button", { name: "Revoke Laptop" }));
    const dialog = screen.getByRole("dialog", { name: "Revoke this device?" });
    expect(edits(dialog)).toEqual(["Customer: Acme Tools"]);
    expect(writes).toHaveLength(1);
    press("Revoke and sign out");
    await waitFor(() => expect(router.state.location.pathname).toBe("/login"));
    expect(writes.slice(1)).toEqual([`/settings/devices/${LAPTOP.id}`]);
  });
});
