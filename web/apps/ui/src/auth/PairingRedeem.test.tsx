import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { routes } from "../routes";
import { PAIRING_FORMAT, PAIRING_INVALID, PAIRING_LIMITED } from "./messages";

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
const user = {
  user_id: "user-1",
  login: "owner",
  display_name: "Owner",
  email: "owner@example.com",
  provider: "email",
  is_admin: true,
  hasPassword: true,
};
const device = {
  id: "0123456789abcdef0123456789abcdef",
  device_name: "Shop tablet",
  user_agent: "Fixture browser",
  provider: "email",
  created_at: "2026-12-01T12:00:00.000Z",
  last_seen_at: "2026-12-01T12:00:00.000Z",
  paired_at: "2026-12-01T12:00:00.000Z",
  expires_at: "2026-12-15T12:00:00.000Z",
  current: true,
};
const CODE = "482913";

function renderLogin(entry: string, redeem: () => Response) {
  const fetchMock = vi.fn((path: string, _init?: RequestInit) =>
    Promise.resolve().then(() => {
      if (path === "/auth/status") return json({ setup_required: false });
      if (path === "/auth/pairing-codes/redeem") return redeem();
      return json({ detail: "refused" }, 401);
    }),
  );
  vi.stubGlobal("fetch", fetchMock);
  const router = createMemoryRouter(routes, { initialEntries: [entry] });
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({ queries: { ...queryClient.getDefaultOptions().queries, retry: false } });
  render(<App router={router} queryClient={queryClient} />);
  const redeemed = () =>
    fetchMock.mock.calls
      .filter(([path]) => path === "/auth/pairing-codes/redeem")
      .map(([, init]) => JSON.parse(String(init?.body)) as unknown);
  return { router, redeemed };
}

const pairForm = () => screen.findByRole("form", { name: "Pair with a code" });

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("pairing on sign-in", () => {
  it("opens prefilled from a pairing link, scrubs the code from the URL, and signs in", async () => {
    const { router, redeemed } = renderLogin(`/login?next=%2Fsettings#pairing-code=${CODE}`, () => json({ user, device }));
    const form = await pairForm();
    expect((within(form).getByLabelText("Pairing code") as HTMLInputElement).value).toBe(CODE);
    await waitFor(() => expect(router.state.location.hash).toBe(""));
    expect(router.state.location.search).toBe("?next=%2Fsettings");
    expect(router.state.historyAction).toBe("REPLACE");
    fireEvent.change(within(form).getByLabelText("Device name (optional)"), { target: { value: " Shop tablet " } });
    fireEvent.click(within(form).getByRole("button", { name: "Pair this device" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/settings"));
    expect(redeemed()).toEqual([{ code: CODE, device_name: "Shop tablet" }]);
  });

  it("stays closed without a link and sends no device name when none is given", async () => {
    const { redeemed, router } = renderLogin("/login", () => json({ user, device }));
    const toggle = await screen.findByRole("button", { name: "Pair with a 6-digit code" });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByRole("form", { name: "Pair with a code" })).toBeNull();
    fireEvent.click(toggle);
    const form = await pairForm();
    fireEvent.change(within(form).getByLabelText("Pairing code"), { target: { value: "12 34" } });
    fireEvent.click(within(form).getByRole("button", { name: "Pair this device" }));
    expect(within(form).getByRole("alert").textContent).toBe(PAIRING_FORMAT);
    fireEvent.change(within(form).getByLabelText("Pairing code"), { target: { value: CODE } });
    fireEvent.click(within(form).getByRole("button", { name: "Pair this device" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/today"));
    expect(redeemed()).toEqual([{ code: CODE }]);
  });

  it.each([
    [401, "Invalid or expired pairing code", PAIRING_INVALID],
    [429, "Too many pairing attempts; try again later", PAIRING_LIMITED],
  ])("shows a %i refusal without repeating the code", async (status, detail, shown) => {
    const { router } = renderLogin(`/login#pairing-code=${CODE}`, () => json({ detail }, status));
    const form = await pairForm();
    fireEvent.click(within(form).getByRole("button", { name: "Pair this device" }));
    expect((await within(form).findByRole("alert")).textContent).toBe(shown);
    expect(within(form).getByRole("alert").textContent).not.toContain(CODE);
    expect(router.state.location.pathname).toBe("/login");
  });
});
