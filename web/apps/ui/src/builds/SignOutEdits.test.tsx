import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { json } from "../core/response.test-utils";
import { health, renderAt } from "./sendQueueFake.test-utils";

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
async function typeCustomer(
  save: () => Response | Promise<Response>,
  logout = () => Promise.resolve(json({ ok: true })),
) {
  const writes: string[] = [];
  const fetchMock = vi.fn((path: string, init?: RequestInit) => {
    if (init?.method && init.method !== "GET") {
      writes.push(path);
      if (path === `${PLAN}/drafts/header`) return Promise.resolve(save());
      if (path === "/auth/logout") return logout();
      if (path === `/settings/devices/${LAPTOP.id}`) return Promise.resolve(json({ success: true }));
      throw new Error(`Unexpected write to ${path}`);
    }
    const found = reads[path];
    return Promise.resolve(found ? json(found) : json({ detail: "Not found" }, 404));
  });
  const { router } = renderAt(fetchMock, "/builds/2/plan");
  const box = await screen.findByRole<HTMLInputElement>("textbox", { name: "Customer" });
  const type = (...values: string[]) => {
    act(() => box.focus());
    for (const value of values) fireEvent.change(box, { target: { value } });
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

  it("locks the Plan while signing out and restores it on refusal", async () => {
    const { promise, resolve } = Promise.withResolvers<Response>();
    const { writes, box } = await typeCustomer(refuse, () => promise);
    await screen.findByText(/Too long/);
    press("Sign out");
    press("Sign out anyway");
    const locked = box.readOnly;
    resolve(json({ detail: "Refused" }, 403));
    await screen.findByText(/Sign-out did not finish/);
    expect(locked).toBe(true);
    expect(box.readOnly).toBe(false);
    expect(box.value).toBe("Acme Tools");
    expect(writes).toEqual([`${PLAN}/drafts/header`, "/auth/logout"]);
  });

  it("asks nothing once the value is set back", async () => {
    const { router, type } = await typeCustomer(refuse);
    await screen.findByText(/Too long/);
    type("");
    press("Sign out");
    await waitFor(() => expect(router.state.location.pathname).toBe("/login"));
  });

  it.each([
    ["Sign out", "/auth/logout"],
    ["Revoke and sign out", `/settings/devices/${LAPTOP.id}`],
  ])("%s names a retyped pending value and proceeds without waiting for it", async (action, path) => {
    const { router, writes, type } = await typeCustomer(() => new Promise(() => {}));
    type("Acme Tools!", "Acme Tools");
    if (action === "Sign out") {
      press("Sign out");
    } else {
      fireEvent.click(screen.getByRole("link", { name: "Settings" }));
      fireEvent.click(await screen.findByRole("button", { name: "Revoke Laptop" }));
    }
    expect(writes).toEqual([`${PLAN}/drafts/header`]);
    expect(edits(screen.getByRole("dialog"))).toEqual(["Customer: Acme Tools"]);
    press(action === "Sign out" ? "Sign out anyway" : action);
    await waitFor(() => expect(router.state.location.pathname).toBe("/login"));
    expect(writes.slice(1)).toEqual([path]);
  });
});
