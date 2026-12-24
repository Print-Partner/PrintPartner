import type { Health } from "@print-partner/rust-client";
import type { QueryClient } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import axe from "axe-core";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { typeOnPage } from "../frame/typedText.test-utils";
import { routes } from "../routes";

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

const MODULES: NonNullable<Health["modules"]> = [
  { module: "farm", state: "on" },
  { module: "spoolman", state: "off", reason: "default_off" },
  { module: "orders", state: "off", reason: "turned_off" },
  { module: "bambu", state: "off", reason: "setting_unreadable" },
  { module: "assembly_tracking", state: "on" },
];

const health = (modules: Health["modules"] = MODULES): Health => ({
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
  modules,
});

/**
 * A fake core that answers every request with `answer`, and records the paths. The Printers
 * and Integrations sections' own reads answer empty lists; Printers.test.tsx and
 * Integrations.test.tsx cover those sections.
 */
type FetchMock = ReturnType<
  typeof vi.fn<(path: string, init?: RequestInit) => Promise<Response>>
> & {
  settled: () => Promise<void>;
};

const EMPTY_SECTIONS: Record<string, unknown> = {
  "/api/v2/printers": { printers: [] },
  "/api/v2/integrations": { integrations: [] },
  "/settings/devices": { total: 0, devices: [] },
};
function core(
  answer: (path: string, init?: RequestInit) => Response | Promise<Response>,
  sections: Record<string, unknown> = EMPTY_SECTIONS,
): FetchMock {
  const pending = new Set<Promise<unknown>>();
  const fn = vi.fn((path: string, init?: RequestInit) => {
    const request = Promise.resolve().then(() =>
      path in sections ? json(sections[path]) : answer(path, init),
    );
    const tracked = request.then(
      () => undefined,
      () => undefined,
    );
    pending.add(tracked);
    void tracked.finally(() => pending.delete(tracked));
    return request;
  });
  return Object.assign(fn, {
    async settled() {
      while (pending.size > 0) {
        await Promise.all([...pending]);
      }
    },
  });
}

const SETTINGS_QUERIES = [
  ["core", "health"],
  ["core", "modules"],
  ["core", "printers"],
  ["core", "integrations"],
  ["core", "devices"],
] as const;

function isQuerySettled(
  queryClient: QueryClient,
  key: readonly unknown[],
  allowError: boolean,
): boolean {
  const state = queryClient.getQueryState(key);
  if (!state || state.fetchStatus !== "idle") return false;
  return state.status === "success" || (allowError && state.status === "error");
}

function findSettledQueryError(
  queryClient: QueryClient,
  keys: readonly (readonly unknown[])[],
): Error | undefined {
  for (const key of keys) {
    const state = queryClient.getQueryState(key);
    if (state?.status === "error" && state.fetchStatus === "idle") {
      return state.error instanceof Error
        ? state.error
        : new Error(`Query ${JSON.stringify(key)} failed`);
    }
  }
  return undefined;
}

async function waitForQueries(
  queryClient: QueryClient,
  keys: readonly (readonly unknown[])[],
  fetchMock?: FetchMock,
  allowError = false,
) {
  const ready = () =>
    queryClient.isFetching() === 0 &&
    keys.every((key) => isQuerySettled(queryClient, key, allowError));

  if (!ready()) {
    await new Promise<void>((resolve, reject) => {
      let unsubscribe = () => {};
      const check = () => {
        const error = allowError ? undefined : findSettledQueryError(queryClient, keys);
        if (error) {
          unsubscribe();
          reject(error);
          return;
        }
        if (ready()) {
          unsubscribe();
          resolve();
        }
      };
      unsubscribe = queryClient.getQueryCache().subscribe(check);
      check();
    });
  }
  await fetchMock?.settled();
}

async function waitForModulesLoaded(queryClient: QueryClient, fetchMock?: FetchMock) {
  await waitForQueries(queryClient, SETTINGS_QUERIES, fetchMock);
  await act(async () => {
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
  });
  await waitFor(
    () => {
      expect(document.querySelector('[data-status="online"]')).not.toBeNull();
      expect(screen.queryByText("Loading printers.")).toBeNull();
      expect(screen.queryByText("Loading integrations.")).toBeNull();
      expect(screen.getByRole("region", { name: "Modules" })).toBeTruthy();
    },
    { timeout: 8_000 },
  );
  return screen.getByRole("region", { name: "Modules" });
}

function renderSettings(fetchImpl: ReturnType<typeof core>) {
  vi.stubGlobal("fetch", fetchImpl);
  const router = createMemoryRouter(routes, { initialEntries: ["/settings"] });
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({
    queries: { ...queryClient.getDefaultOptions().queries, retry: false },
  });
  render(<App router={router} queryClient={queryClient} />);
  return { queryClient, router };
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const moduleRow = (name: string) =>
  screen.getByText(name, { selector: "dt" }).closest(".pp-fact") as HTMLElement;

describe("SET-01 Module state and off reasons come from Rust", () => {
  it("lists every Module from GET /health, on or off, with its off reason", async () => {
    const fetchMock = core(() => json(health()));
    const { queryClient } = renderSettings(fetchMock);
    const modules = await waitForModulesLoaded(queryClient, fetchMock);
    const names = within(modules)
      .getAllByRole("term")
      .map((dt) => dt.textContent);
    expect(names).toEqual(["Farm", "Spoolman", "Orders", "Bambu", "Assembly tracking"]);
    expect(moduleRow("Farm")).toHaveProperty("dataset.moduleState", "on");
    expect(within(moduleRow("Farm")).getByText(/^On/)).toBeTruthy();
    expect(within(moduleRow("Spoolman")).getByText("Off by default. You have not turned it on.")).toBeTruthy();
    expect(within(moduleRow("Orders")).getByText("You turned it off.")).toBeTruthy();
    expect(
      within(moduleRow("Bambu")).getByText(
        "Off because its setting could not be read. The core tries again.",
      ),
    ).toBeTruthy();
    expect(within(modules).getAllByRole("button")).toHaveLength(5);
    expect(screen.getByRole("button", { name: "Turn Bambu on" }).getAttribute("aria-disabled")).toBe("true");
    // Only the core's /health and the Printers, Integrations and devices lists are read.
    expect(new Set(fetchMock.mock.calls.map(([path]) => path))).toEqual(
      new Set(["/health", "/api/v2/printers", "/api/v2/integrations", "/settings/devices"]),
    );
  });

  it("names the sections in a list of in-page links, keyboard reachable", async () => {
    const fetchMock = core(() => json(health()));
    const { queryClient } = renderSettings(fetchMock);
    await waitForModulesLoaded(queryClient, fetchMock);
    const nav = screen.getByRole("navigation", { name: "Settings sections" });
    const links = within(nav).getAllByRole("link");
    expect(links.map((a) => [a.textContent, a.getAttribute("href")])).toEqual([
      ["Modules", "#modules"],
      ["Printers", "#printers"],
      ["Integrations", "#integrations"],
      ["Sharing and devices", "#sharing"],
      ["Backups", "#backups"],
    ]);
    const sharing = screen.getByRole("region", { name: "Sharing and devices" });
    expect(within(sharing).getByRole("button", { name: "Pair a device" })).toBeTruthy();
    const backups = screen.getByRole("region", { name: "Backups" });
    expect(within(backups).queryByText("Not available yet.")).toBeNull();
    expect(within(backups).getByRole("button", { name: "Create backup" })).toBeTruthy();
  });
});

describe("SET-05 Settings screen states", () => {
  it("shows the loading state while /health has not answered", async () => {
    renderSettings(core(() => new Promise<Response>(() => {})));
    expect(await screen.findByText("Loading Settings")).toBeTruthy();
    expect(document.querySelector("[data-state=loading]")).not.toBeNull();
  });

  it("is empty when the core lists no Modules", async () => {
    const { modules: _omitted, ...withoutModules } = health();
    const fetchMock = core(() => json(withoutModules));
    const { queryClient } = renderSettings(fetchMock);
    await waitForQueries(queryClient, [["core", "health"], ["core", "modules"]], fetchMock);
    expect(
      await screen.findByText(
        "This core does not report its Modules, so there is nothing to set yet.",
        undefined,
        { timeout: 8_000 },
      ),
    ).toBeTruthy();
    expect(document.querySelector("[data-state=empty]")).not.toBeNull();
  });

  // A /health that does not answer at all makes the frame offline (the case below). An answer
  // the generated schema rejects leaves the core reachable, so Settings shows its error.
  it("shows an error, with Retry, when /health answers with a body it cannot read", async () => {
    const fetchMock = core(() => json({ ok: "yes" }));
    const { queryClient } = renderSettings(fetchMock);
    await waitForQueries(queryClient, [["core", "health"], ["core", "modules"]], fetchMock, true);
    const alert = await screen.findByRole("alert", undefined, { timeout: 8_000 });
    expect(alert.textContent).toContain("Could not load Settings.");
    expect(within(alert).getByRole("button", { name: "Retry" })).toBeTruthy();
  });

  it("keeps the last Module list, with its time, when a later read fails", async () => {
    let fail = false;
    const fetchMock = core(() => (fail ? json({ ok: "yes" }) : json(health())));
    const { queryClient } = renderSettings(fetchMock);
    await waitForModulesLoaded(queryClient, fetchMock);
    fail = true;
    await queryClient.refetchQueries({ queryKey: ["core", "modules"] });
    const alert = await screen.findByRole("alert", undefined, { timeout: 8_000 });
    expect(alert.textContent).toContain("Could not refresh Settings.");
    expect(alert.querySelector("time")).not.toBeNull();
    expect(screen.getByRole("region", { name: "Modules" })).toBeTruthy();
  });

  it("keeps the last Module list, offline, when the core goes away", async () => {
    let down = false;
    const fetchMock = core(() =>
      down ? Promise.reject(new TypeError("Failed to fetch")) : json(health()),
    );
    const { queryClient } = renderSettings(fetchMock);
    await waitForModulesLoaded(queryClient, fetchMock);
    down = true;
    await queryClient.refetchQueries({ queryKey: ["core", "health"] });
    await waitFor(() => expect(document.querySelector("[data-state=offline]")).not.toBeNull(), {
      timeout: 8_000,
    });
    expect(screen.getByText(/Showing what was loaded at/)).toBeTruthy();
    expect(screen.getByRole("region", { name: "Modules" })).toBeTruthy();
    expect(screen.getByRole("navigation", { name: "Settings sections" })).toBeTruthy();
  });

  it("is offline, with no Module list, when the core cannot be reached", async () => {
    const fetchMock = core(() => Promise.reject(new TypeError("Failed to fetch")));
    const { queryClient } = renderSettings(fetchMock);
    await waitForQueries(queryClient, [["core", "health"], ["core", "modules"]], fetchMock, true);
    await waitFor(() => expect(document.querySelector("[data-state=offline]")).not.toBeNull(), {
      timeout: 8_000,
    });
    expect(screen.getByText(/Settings has not loaded yet\./)).toBeTruthy();
    expect(screen.queryByRole("region", { name: "Modules" })).toBeNull();
    // No section exists to link to, so no section links either.
    expect(screen.queryByRole("navigation", { name: "Settings sections" })).toBeNull();
  });
});


describe("Module changes use the Rust route", () => {
  function changingCore(effect?: (apply: () => Health["modules"]) => Response | Promise<Response>) {
    let modules = MODULES.map((m) => ({ ...m }));
    const writes: { path: string; body: unknown }[] = [];
    const fetchMock = core((path, init) => {
      if (init?.method === "PUT") {
        const body = JSON.parse(String(init.body)) as { on: boolean };
        writes.push({ path, body });
        const apply = () => {
          modules = modules.map((m) => m.module === path.split("/").at(-1)
            ? body.on ? { module: m.module, state: "on" as const }
              : { module: m.module, state: "off" as const, reason: "turned_off" as const }
            : m);
          return modules;
        };
        return effect ? effect(apply) : json({ modules: apply() });
      }
      return json(health(modules));
    });
    return { fetchMock, writes };
  }

  it("confirms an off change once, adopts Rust's state and invalidates dependent reads", async () => {
    const { fetchMock, writes } = changingCore();
    const { queryClient } = renderSettings(fetchMock);
    await waitForModulesLoaded(queryClient, fetchMock);
    queryClient.setQueryData(["core", "builds"], { cached: true });
    fireEvent.click(screen.getByRole("button", { name: "Turn Farm off" }));
    const dialog = screen.getByRole("dialog", { name: "Turn Farm off?" });
    expect(within(dialog).getByText(/does not stop a printer/)).toBeTruthy();
    expect(writes).toHaveLength(0);
    fireEvent.click(within(dialog).getByRole("button", { name: "Confirm Module change" }));
    await screen.findByText("Module settings saved.", undefined, { timeout: 8_000 });
    await waitFor(() => expect(queryClient.isMutating()).toBe(0), { timeout: 8_000 });
    expect(writes).toEqual([{ path: "/api/v2/modules/farm", body: { on: false } }]);
    expect(moduleRow("Farm").dataset.moduleState).toBe("off");
    expect(queryClient.getQueryData<Health>(["core", "modules"])?.modules?.[0]?.state).toBe("off");
    expect(queryClient.getQueryState(["core", "builds"])?.isInvalidated).toBe(true);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("opens sign-in with next when a Module change answers 401", async () => {
    // Only writes marked to keep their edits (the Plan's) stay on the page after a 401.
    const { fetchMock } = changingCore(() => json({ detail: "refused" }, 401));
    const { queryClient, router } = renderSettings(fetchMock);
    await waitForModulesLoaded(queryClient, fetchMock);
    fireEvent.click(screen.getByRole("button", { name: "Turn Orders on" }));
    fireEvent.click(screen.getByRole("button", { name: "Confirm Module change" }));
    await waitFor(
      () =>
        expect(router.state.location.pathname + router.state.location.search).toBe(
          "/login?next=%2Fsettings",
        ),
      { timeout: 8_000 },
    );
  });

  it("turns on an off Module through the same absolute-state contract", async () => {
    const { fetchMock, writes } = changingCore();
    const { queryClient } = renderSettings(fetchMock);
    await waitForModulesLoaded(queryClient, fetchMock);
    fireEvent.click(screen.getByRole("button", { name: "Turn Orders on" }));
    fireEvent.click(screen.getByRole("button", { name: "Confirm Module change" }));
    await screen.findByText("Module settings saved.", undefined, { timeout: 8_000 });
    await waitFor(() => expect(queryClient.isMutating()).toBe(0), { timeout: 8_000 });
    expect(writes).toEqual([{ path: "/api/v2/modules/orders", body: { on: true } }]);
    expect(moduleRow("Orders").dataset.moduleState).toBe("on");
  });

  it("cancels without writing and returns keyboard focus to the opener", async () => {
    const { fetchMock, writes } = changingCore();
    const { queryClient } = renderSettings(fetchMock);
    await waitForModulesLoaded(queryClient, fetchMock);
    const opener = screen.getByRole("button", { name: "Turn Farm off" });
    opener.focus();
    fireEvent.click(opener);
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(document.activeElement).toBe(opener));
    expect(writes).toHaveLength(0);
    expect(screen.queryByRole("dialog")).toBeNull();
    fireEvent.click(opener);
    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    await waitFor(() => expect(document.activeElement).toBe(opener));
    expect(writes).toHaveLength(0);
  });

  it("does not change displayed state early or send a second pending request", async () => {
    let finish: (() => void) | undefined;
    const { fetchMock, writes } = changingCore((apply) => new Promise<Response>((resolve) => {
      finish = () => resolve(json({ modules: apply() }));
    }));
    const { queryClient } = renderSettings(fetchMock);
    await waitForModulesLoaded(queryClient, fetchMock);
    fireEvent.click(screen.getByRole("button", { name: "Turn Farm off" }));
    const confirm = screen.getByRole("button", { name: "Confirm Module change" });
    fireEvent.click(confirm);
    fireEvent.click(confirm);
    await screen.findByText("Saving Module state.");
    expect(writes).toHaveLength(1);
    expect(moduleRow("Farm").dataset.moduleState).toBe("on");
    expect(confirm.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.getByText("Saving Module state.")).toBeTruthy();
    finish!();
    await screen.findByText("Module settings saved.", undefined, { timeout: 8_000 });
    expect(moduleRow("Farm").dataset.moduleState).toBe("off");
  });

  it("keeps the shared pending lock when Settings is left and remounted", async () => {
    let finish: (() => void) | undefined;
    const { fetchMock, writes } = changingCore((apply) => new Promise<Response>((resolve) => {
      finish = () => resolve(json({ modules: apply() }));
    }));
    const { queryClient, router } = renderSettings(fetchMock);
    await waitForModulesLoaded(queryClient, fetchMock);
    fireEvent.click(screen.getByRole("button", { name: "Turn Farm off" }));
    fireEvent.click(screen.getByRole("button", { name: "Confirm Module change" }));
    await screen.findByText("Saving Module state.");
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    await act(() => router.navigate("/type"));
    await act(() => router.navigate("/settings"));
    const orders = await screen.findByRole("button", { name: "Turn Orders on" }, { timeout: 8_000 });
    expect(orders.getAttribute("aria-disabled")).toBe("true");
    expect(screen.getByText("Saving Module state.")).toBeTruthy();
    fireEvent.click(orders);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(writes).toHaveLength(1);
    finish!();
    await screen.findByRole("button", { name: "Turn Farm on" }, { timeout: 8_000 });
    await waitFor(() => expect(orders.getAttribute("aria-disabled")).toBeNull(), { timeout: 8_000 });
    expect(moduleRow("Farm").dataset.moduleState).toBe("off");
    expect(writes).toHaveLength(1);
  });

  it("keeps canonical state and does not automatically retry a refusal", async () => {
    const { fetchMock, writes } = changingCore(() => json({ detail: "Busy" }, 503));
    const { queryClient } = renderSettings(fetchMock);
    await waitForModulesLoaded(queryClient, fetchMock);
    fireEvent.click(screen.getByRole("button", { name: "Turn Farm off" }));
    fireEvent.click(screen.getByRole("button", { name: "Confirm Module change" }));
    expect((await screen.findByRole("alert", undefined, { timeout: 8_000 })).textContent).toContain("Busy");
    expect(moduleRow("Farm").dataset.moduleState).toBe("on");
    fireEvent.click(screen.getByRole("button", { name: "Reload Module state" }));
    expect(writes).toHaveLength(1);
  });

  it("says to check the Module after signing in when the session ended with the change", async () => {
    const { fetchMock } = changingCore(() => json({ detail: "refused" }, 401));
    const { queryClient } = renderSettings(fetchMock);
    await waitForModulesLoaded(queryClient, fetchMock);
    typeOnPage();
    fireEvent.click(screen.getByRole("button", { name: "Turn Farm off" }));
    fireEvent.click(screen.getByRole("button", { name: "Confirm Module change" }));
    await screen.findByText(/After you sign in, check the Module before you change it again\.$/);
  });

  it("reconciles a lost reply through reads without repeating the write", async () => {
    const { fetchMock, writes } = changingCore((apply) => {
      apply();
      throw new TypeError("Failed to fetch");
    });
    const { queryClient } = renderSettings(fetchMock);
    await waitForModulesLoaded(queryClient, fetchMock);
    fireEvent.click(screen.getByRole("button", { name: "Turn Farm off" }));
    fireEvent.click(screen.getByRole("button", { name: "Confirm Module change" }));
    await screen.findByRole("alert", undefined, { timeout: 8_000 });
    await waitFor(() => expect(queryClient.isMutating()).toBe(0), { timeout: 8_000 });
    await waitForQueries(queryClient, SETTINGS_QUERIES, fetchMock);
    await waitFor(() => expect(moduleRow("Farm").dataset.moduleState).toBe("off"), {
      timeout: 8_000,
    });
    expect(writes).toHaveLength(1);
  });

  it("keeps an unreadable Module unavailable without guessing its state", async () => {
    const { fetchMock, writes } = changingCore();
    const { queryClient } = renderSettings(fetchMock);
    await waitForModulesLoaded(queryClient, fetchMock);
    fireEvent.click(screen.getByRole("button", { name: "Turn Bambu on" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(writes).toHaveLength(0);
  });

  it("blocks an open confirmation when the core can no longer read the setting", async () => {
    const { fetchMock, writes } = changingCore();
    const { queryClient } = renderSettings(fetchMock);
    await waitForModulesLoaded(queryClient, fetchMock);
    fireEvent.click(screen.getByRole("button", { name: "Turn Farm off" }));
    act(() => {
      queryClient.setQueryData(["core", "modules"], health(MODULES.map((m) =>
        m.module === "farm" ? { module: "farm", state: "off", reason: "setting_unreadable" } : m,
      )));
    });
    const confirm = screen.getByRole("button", { name: "Confirm Module change" });
    await waitFor(() => expect(confirm.getAttribute("aria-disabled")).toBe("true"));
    expect(screen.getByRole("button", { name: "Confirm Module change", description: /cannot read/ })).toBe(confirm);
    fireEvent.click(confirm);
    expect(writes).toHaveLength(0);
  });

  it("blocks confirmation if connectivity is lost while the dialog is open", async () => {
    const { fetchMock, writes } = changingCore();
    const base = fetchMock.getMockImplementation()!;
    let offline = false;
    fetchMock.mockImplementation((path, init) => offline ? Promise.reject(new TypeError("offline")) : base(path, init));
    const { queryClient } = renderSettings(fetchMock);
    await waitForModulesLoaded(queryClient, fetchMock);
    fireEvent.click(screen.getByRole("button", { name: "Turn Farm off" }));
    offline = true;
    await queryClient.refetchQueries({ queryKey: ["core", "health"] });
    const confirm = screen.getByRole("button", { name: "Confirm Module change" });
    await waitFor(() => expect(confirm.getAttribute("aria-disabled")).toBe("true"));
    expect(screen.getByRole("button", { name: "Confirm Module change", description: /Offline:/ })).toBe(confirm);
    fireEvent.click(confirm);
    expect(writes).toHaveLength(0);
  });
});

describe("missing restored credentials on /settings (GRE-2168)", () => {
  it("renders missing-credential cues in Printers and Integrations, documents exclusion in Backups, and passes axe-core", async () => {
    const fetchMock = core(() => json(health()), {
      "/api/v2/printers": {
        printers: [{
          id: "p-mk4",
          name: "MK4",
          model: "Prusa MK4",
          integration: { id: "i-mk4", kind: "prusalink", connection: "c0de" },
          state: { execution: "idle", bed_clear: "clear", display: "ready" },
          reason: null,
          last_heard_at: null,
          progress_percent: null,
          loaded_filaments: [],
        }],
      },
      "/api/v2/integrations": {
        integrations: [{
          id: "i-mk4",
          kind: "prusalink",
          name: "MK4",
          enabled: true,
          base_url: "http://mk4.invalid/",
          username: "maker",
          has_api_key: false,
          has_password: false,
          revision: "rev-1",
        }],
      },
      "/settings/devices": { total: 0, devices: [] },
    });

    const { queryClient } = renderSettings(fetchMock);
    await waitForModulesLoaded(queryClient, fetchMock);

    const printers = screen.getByRole("region", { name: "Printers" });
    const integrations = screen.getByRole("region", { name: "Integrations" });
    const backups = screen.getByRole("region", { name: "Backups" });

    expect(printers.querySelector('[data-credential-status="missing"]')?.textContent).toBe(
      "Password not saved — edit to re-enter if restored from a backup.",
    );
    expect(within(integrations).getByRole("note").textContent).toContain(
      "Whole-installation backups exclude saved keys, passwords, and webhooks",
    );
    expect(integrations.querySelector('[data-credential-status="missing"]')?.textContent).toBe(
      "Password not saved — edit in Printers to re-enter if restored from a backup.",
    );
    expect(within(backups).getByText(/Whole-installation backups exclude saved credentials/)).toBeTruthy();

    const results = await axe.run(document.body, {
      runOnly: { type: "tag", values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"] },
      rules: { "color-contrast": { enabled: false } },
    });
    expect(results.violations).toEqual([]);
  });
});
