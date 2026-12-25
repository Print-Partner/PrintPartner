import { onlineManager } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { fetchCore } from "../core/client";
import { redirectServers } from "../core/redirectServers.test-utils";
import { routes } from "../routes";

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

const HEALTH = {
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
  modules: [{ module: "farm", state: "on" }],
};

const device = (id: string, name: string | null, current: boolean) => ({
  id: id.repeat(32),
  device_name: name,
  user_agent: name ? `${name} browser` : null,
  provider: "email",
  created_at: "2026-12-01T12:00:00.000Z",
  last_seen_at: "2026-12-01T12:05:00.000Z",
  paired_at: current ? null : "2026-12-01T12:00:00.000Z",
  expires_at: "2026-12-15T12:00:00.000Z",
  current,
});
const LAPTOP = device("a", "Laptop", true);
const TABLET = device("b", "Shop tablet", false);
const CODE = "482913";
const ISSUED = {
  code: CODE,
  qr_url: `http://127.0.0.1:3001/login#pairing-code=${CODE}`,
  expires_at: "2026-12-01T12:05:00.000Z",
  ttl_seconds: 300,
};

type Call = { path: string; method: string };

function renderSettings(
  list: () => Response,
  extra: (path: string, method: string, init?: RequestInit) => Response | Promise<Response> | undefined = () => undefined,
) {
  const calls: Call[] = [];
  const fetchMock = vi.fn((path: string, init?: RequestInit) =>
    Promise.resolve().then(() => {
      const method = init?.method ?? "GET";
      calls.push({ path, method });
      const answered = extra(path, method, init);
      if (answered) return answered;
      if (path === "/health") return json(HEALTH);
      if (path === "/api/v2/printers") return json({ printers: [] });
      if (path === "/api/v2/integrations") return json({ integrations: [] });
      if (path === "/settings/devices") return list();
      if (path === "/auth/status") return json({ setup_required: false });
      return json({ detail: `unexpected ${path}` }, 404);
    }),
  );
  vi.stubGlobal("fetch", fetchMock);
  const router = createMemoryRouter(routes, { initialEntries: ["/settings"] });
  const queryClient = createQueryClient();
  const defaults = queryClient.getDefaultOptions();
  queryClient.setDefaultOptions({ ...defaults, queries: { ...defaults.queries, retry: false } });
  render(<App router={router} queryClient={queryClient} />);
  return { router, calls, writes: () => calls.filter((call) => call.method !== "GET") };
}

const section = () => screen.findByRole("region", { name: "Sharing and devices" });
const row = (name: string) => screen.getByText(name, { selector: "dt" }).closest(".pp-fact") as HTMLElement;

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("Settings devices", () => {
  it("lists each session with its current badge and never a token", async () => {
    renderSettings(() => json({ total: 2, devices: [LAPTOP, { ...TABLET, device_name: null, user_agent: null }] }));
    await section();
    await screen.findByText("Laptop", { selector: "dt" });
    expect(within(row("Laptop")).getByText("Current device")).toBeTruthy();
    expect(within(row("Laptop")).getByText("Laptop browser")).toBeTruthy();
    expect(within(row("Laptop")).getByText(/Signed in .* · Last seen .* · Session ends/)).toBeTruthy();
    const unnamed = row("Unnamed device");
    expect(within(unnamed).getByText("Browser not reported")).toBeTruthy();
    expect(within(unnamed).getByText(/^Paired /)).toBeTruthy();
    expect(within(unnamed).queryByText("Current device")).toBeNull();
    expect(document.body.textContent).not.toMatch(/pp_session|token|digest/i);
  });

  it("shows the loading, empty and error states", async () => {
    let answer = () => json({ detail: "Authentication unavailable" }, 500);
    renderSettings(() => answer());
    const sharing = await section();
    expect(await within(sharing).findByText(/Could not load the devices/)).toBeTruthy();
    answer = () => json({ total: 0, devices: [] });
    fireEvent.click(within(sharing).getByRole("button", { name: "Reload devices" }));
    expect(await within(sharing).findByText("No devices are signed in.")).toBeTruthy();
  });

  it("pairs a device: code, countdown, copy buttons and an offline QR code", async () => {
    // The link copy is refused, as a browser without clipboard permission does.
    const writeText = vi.fn((text: string) => (text === CODE ? Promise.resolve() : Promise.reject(new Error("denied"))));
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
    const { writes } = renderSettings(() => json({ total: 1, devices: [LAPTOP] }), (path, method) =>
      path === "/auth/pairing-codes" && method === "POST" ? json(ISSUED, 201) : undefined);
    const sharing = await section();
    fireEvent.click(within(sharing).getByRole("button", { name: "Pair a device" }));
    expect(await within(sharing).findByText(CODE)).toBeTruthy();
    expect(within(sharing).getByText(/Expires in [45]:\d\d/)).toBeTruthy();
    const qr = within(sharing).getByRole("img", { name: "QR code for the pairing link" });
    expect(qr.getAttribute("data-qr-size")).toBe("33");
    expect(qr.querySelector("image, use, foreignObject")).toBeNull();
    fireEvent.click(within(sharing).getByRole("button", { name: "Copy code" }));
    expect(await within(sharing).findByText("Code copied.")).toBeTruthy();
    fireEvent.click(within(sharing).getByRole("button", { name: "Copy pairing link" }));
    expect(await within(sharing).findByText(/Could not copy the pairing link/)).toBeTruthy();
    expect(writeText.mock.calls).toEqual([[CODE], [ISSUED.qr_url]]);
    expect(writes()).toEqual([{ path: "/auth/pairing-codes", method: "POST" }]);
    expect(within(sharing).getByRole("button", { name: "New pairing code" })).toBeTruthy();
  });

  it("revokes another device at once and reads the list again", async () => {
    let devices = [LAPTOP, TABLET];
    const { writes } = renderSettings(() => json({ total: devices.length, devices }), (_path, method) => {
      if (method !== "DELETE") return undefined;
      devices = [LAPTOP];
      return json({ success: true });
    });
    await section();
    await screen.findByText("Shop tablet", { selector: "dt" });
    fireEvent.click(within(row("Shop tablet")).getByRole("button", { name: "Revoke Shop tablet" }));
    expect(await screen.findByText("Revoked Shop tablet.")).toBeTruthy();
    await waitFor(() => expect(screen.queryByText("Shop tablet", { selector: "dt" })).toBeNull());
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(writes()).toEqual([{ path: `/settings/devices/${TABLET.id}`, method: "DELETE" }]);
  });

  it("asks before revoking this device, then signs out", async () => {
    const { router, writes } = renderSettings(() => json({ total: 1, devices: [LAPTOP] }), (_path, method) =>
      method === "DELETE" ? json({ success: true }) : undefined);
    await section();
    await screen.findByText("Laptop", { selector: "dt" });
    const revoke = () => fireEvent.click(within(row("Laptop")).getByRole("button", { name: "Revoke Laptop" }));
    revoke();
    fireEvent.click(within(screen.getByRole("dialog", { name: "Revoke this device?" })).getByRole("button", { name: "Cancel" }));
    expect(writes()).toEqual([]);
    revoke();
    fireEvent.click(within(screen.getByRole("dialog", { name: "Revoke this device?" }))
      .getByRole("button", { name: "Revoke and sign out" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/login"));
    // A write that still waits must not reach the next session.
    await expect(fetchCore("/api/v2/plans", { method: "POST" })).rejects.toThrow("this try was not sent");
    expect(writes()).toEqual([{ path: `/settings/devices/${LAPTOP.id}`, method: "DELETE" }]);
  });

  it.each([
    ["lost", () => Promise.reject(new TypeError("Failed to fetch"))],
    ["cut off", () => new Response('{"success":', { status: 200 })],
  ])("sends no write after revoking this device when the answer was %s", async (_, lost) => {
    const answers = [lost, () => json({ detail: "Device not found" }, 404), () => json({ success: true })];
    const { router, writes } = renderSettings(() => json({ total: 1, devices: [LAPTOP] }), (_path, method) =>
      method === "DELETE" ? answers.shift()!() : undefined,
    );
    await section();
    await screen.findByText("Laptop", { selector: "dt" });
    fireEvent.click(within(row("Laptop")).getByRole("button", { name: "Revoke Laptop" }));
    const dialog = within(screen.getByRole("dialog", { name: "Revoke this device?" }));
    fireEvent.click(dialog.getByRole("button", { name: "Revoke and sign out" }));
    const alert = await dialog.findByRole("alert");
    expect(alert.textContent).toContain("Whether the device was revoked is not confirmed:");
    expect(alert.textContent).toContain("This page now saves and sends nothing.");
    await expect(fetchCore("/api/v2/plans", { method: "POST" })).rejects.toThrow("this try was not sent");
    const revoked = { path: `/settings/devices/${LAPTOP.id}`, method: "DELETE" };
    expect(writes()).toEqual([revoked]);
    // The core knows no such device now, which the first try can have done.
    fireEvent.click(dialog.getByRole("button", { name: "Revoke and sign out" }));
    await waitFor(() => expect(answers).toHaveLength(1));
    const again = await dialog.findByRole("alert");
    expect(again.textContent).toContain("Whether the device was revoked is not confirmed:");
    await expect(fetchCore("/api/v2/plans", { method: "POST" })).rejects.toThrow("this try was not sent");
    fireEvent.click(dialog.getByRole("button", { name: "Revoke and sign out" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/login"));
    expect(writes()).toEqual([revoked, revoked, revoked]);
  });

  it("revokes another device, and then this one, while the browser reports no network", async () => {
    let devices = [LAPTOP, TABLET];
    const { router, writes } = renderSettings(() => json({ total: devices.length, devices }), (_path, method) => {
      if (method !== "DELETE") return undefined;
      devices = [LAPTOP];
      return json({ success: true });
    });
    await section();
    await screen.findByText("Laptop", { selector: "dt" });
    const revoke = () => within(screen.getByRole("dialog", { name: "Revoke this device?" }))
      .getByRole("button", { name: "Revoke and sign out" });
    try {
      onlineManager.setOnline(false);
      fireEvent.click(within(row("Shop tablet")).getByRole("button", { name: "Revoke Shop tablet" }));
      expect(await screen.findByText("Revoked Shop tablet.")).toBeTruthy();
      fireEvent.click(within(row("Laptop")).getByRole("button", { name: "Revoke Laptop" }));
      expect(revoke().hasAttribute("aria-describedby")).toBe(false);
      fireEvent.click(revoke());
      await waitFor(() => expect(router.state.location.pathname).toBe("/login"));
    } finally {
      act(() => onlineManager.setOnline(true));
    }
    expect(writes().map(({ path }) => path)).toEqual([
      `/settings/devices/${TABLET.id}`,
      `/settings/devices/${LAPTOP.id}`,
    ]);
  });

  describe("redirected revoke", () => {
    it("does not claim it either when the session had ended", async () => {
      const { writes } = renderSettings(
        () => json({ total: 2, devices: [LAPTOP, TABLET] }),
        (_, method) => (method === "DELETE" ? json({ detail: "refused" }, 401) : undefined),
      );
      await section();
      await screen.findByText("Shop tablet", { selector: "dt" });
      // Typed text keeps the page open.
      const box = screen.getByRole("region", { name: "Sharing and devices" }).appendChild(document.createElement("input"));
      fireEvent.input(box, { target: { value: "x" } });
      fireEvent.click(within(row("Shop tablet")).getByRole("button", { name: "Revoke Shop tablet" }));
      const alert = await screen.findByText(/device was/);
      expect(alert.textContent).toBe("Whether the device was revoked is not confirmed: refused.");
      expect(writes()).toHaveLength(1);
    });

    let servers: Awaited<ReturnType<typeof redirectServers>>;
    beforeAll(async () => {
      servers = await redirectServers({ success: true });
    });
    afterAll(() => servers.close());

    it.each([307, 308] as const)(
      "does not claim the device was not revoked when DELETE returns %i",
      async (status) => {
        servers.redirectWith(status);
        const { writes } = renderSettings(
          () => json({ total: 2, devices: [LAPTOP, TABLET] }),
          (path, method, init) =>
            method === "DELETE" ? servers.forward(path, init) : undefined,
        );
        await section();
        await screen.findByText("Shop tablet", { selector: "dt" });
        fireEvent.click(within(row("Shop tablet")).getByRole("button", { name: "Revoke Shop tablet" }));
        const alert = await screen.findByRole("alert");
        expect(alert.textContent).toContain("Whether the device was revoked is not confirmed:");
        expect(alert.textContent).not.toContain("The device was not revoked");
        expect(servers.first).toEqual([`DELETE /settings/devices/${TABLET.id}`]);
        expect(servers.destination).toEqual([]);
        expect(writes()).toEqual([{ path: `/settings/devices/${TABLET.id}`, method: "DELETE" }]);
      },
    );
  });
});
