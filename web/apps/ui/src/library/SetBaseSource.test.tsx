import type {
  Health,
  ProfileLayers,
  ProfileSummary,
  SetBaseRequest,
  SourceList,
} from "@print-partner/rust-client";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { redirectServers } from "../core/redirectServers.test-utils";
import { routes } from "../routes";
import { refusalText } from "../screen/SourceSelect";

// GRE-1866: a scripted core enforcing `expected_base_project_id` identically to Rust.
const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
/** The core's own problem: `application/problem+json`, valid, with the answer's status. */
const problem = (status: number, detail: string, code?: string) =>
  new Response(
    JSON.stringify({ type: "urn:print-partner:problem:validation", title: "Refused", status, detail, ...(code ? { code } : {}) }),
    { status, headers: { "content-type": "application/problem+json" } },
  );

const health: Health = {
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
  modules: [],
};

type Source = SourceList["sources"][number];
type Layer = ProfileLayers["layers"][number];

const storedSource = (id: number, name: string): Source => ({
  id,
  name,
  url: "",
  source_kind: "archive",
  source_type: "local",
  role: "unassigned",
  category: null,
  branch: "main",
  tag: null,
  local_path: null,
  content_available: false,
  last_synced_at: null,
  last_commit_sha: null,
  current_source_revision_id: null,
  docs_url: null,
  manifest_community_slug: null,
  metadata: null,
  naming_use_defaults: true,
  update_status: null,
  update_checked_at: null,
  doc_count: 0,
});

/** A Build as Rust answers one with no accepted Plan yet. */
const storedBuild = (id: number, name: string): ProfileSummary => ({
  id,
  name,
  order_number: null,
  special_request: null,
  part_count: 0,
  accepted_progress: { kind: "empty" },
  build_stale: false,
  freshness: {
    status: "untracked",
    accepted_at: null,
    accepted_input_set_id: null,
    reasons: [{ kind: "no_accepted_inputs" }],
  },
  archived_at: null,
  last_used_at: null,
  customer: null,
  due_date: null,
});

/** What the UI hears for a PUT: a response, or a dropped connection. */
type Answer = () => Response | "drop";

const user = {
  user_id: "user-1",
  login: "owner",
  display_name: "Owner",
  email: "owner@example.com",
  provider: "email",
  is_admin: true,
  hasPassword: true,
};

/** Builds 1000 and 1001, both with no layers, and a Library holding `sources`. */
function scriptedCore({
  sources: names = [],
  baseAnswer,
}: {
  sources?: string[];
  /** Replaces the set-base reply after the base layer is stored, as a lost answer. */
  baseAnswer?: () => Response;
} = {}) {
  const sources = names.map((name, i) => storedSource(i + 1, name));
  const builds = [storedBuild(1000, "Bare"), storedBuild(1001, "Second")];
  const layers = new Map<number, Layer[]>(builds.map((b) => [b.id, []]));
  const basePuts: SetBaseRequest[] = [];
  /** Stores `source` as the base, as the core's PUT does: added, or moved if one exists. */
  const setBase = (buildId: number, source: Source) => {
    layers.set(buildId, [
      {
        id: buildId * 10,
        layer_order: 0,
        layer_type: "base",
        project_id: source.id,
        project_name: source.name,
      },
    ]);
  };
  const setBaseRoute = (buildId: number, init?: RequestInit): Response => {
    const parsed = JSON.parse(String(init?.body)) as Record<string, unknown>;
    if (!Object.hasOwn(parsed, "expected_base_project_id")) return problem(400, "Request is invalid");
    const body = parsed as unknown as SetBaseRequest;
    basePuts.push(body);
    const cur = layers.get(buildId)?.find((l) => l.layer_type === "base")?.project_id ?? null;
    if (cur !== body.expected_base_project_id) {
      return problem(409, "The Build's base Source changed. Reload the Build and try again.", "base_changed");
    }
    const source = sources.find((s) => s.id === body.project_id);
    if (!source) return problem(404, "Project not found");
    setBase(buildId, source);
    return baseAnswer ? baseAnswer() : json({ profile_id: buildId, layers: layers.get(buildId) });
  };
  let signedIn = true;
  let setupRequired = false;
  /** `/auth/*` and `/health`, which answer with or without a session. */
  const authRoute = (path: string): Response | null => {
    if (path === "/health") return json(health);
    if (path === "/auth/status") return json({ setup_required: setupRequired });
    if (path === "/auth/login" || path === "/auth/register") {
      signedIn = true;
      setupRequired = false;
      return json({ user });
    }
    if (path === "/auth/logout") {
      signedIn = false;
      return json({ ok: true });
    }
    return signedIn ? null : problem(401, "Authentication required");
  };
  const route = (path: string, init?: RequestInit): Response => {
    const auth = authRoute(path);
    if (auth) return auth;
    if (path === "/api/v2/tasks") return json({ tasks: [], unavailable: [] });
    if (path === "/api/v1/sources") return json({ sources });
    const files = /^\/api\/v1\/sources\/(\d+)\/files$/.exec(path);
    if (files) return json({ source_id: Number(files[1]), revision_id: null, files: [] });
    const plan = /^\/api\/v2\/plans\/(\d+)(\/.*)?$/.exec(path);
    const build = builds.find((b) => b.id === Number(plan?.[1]));
    if (!plan || !build) return problem(404, "Not scripted");
    const rest = plan[2] ?? "";
    if (rest === "") return json(build);
    if (rest === "/layers") return json({ profile_id: build.id, layers: layers.get(build.id) });
    if (rest === "/layers/base" && init?.method === "PUT") return setBaseRoute(build.id, init);
    if (rest === "/filament-shortfalls") {
      return json({ kind: "module_off", module: "spoolman", reason: "default_off" });
    }
    if (rest === "/workflow") return problem(503, "Workflow not scripted");
    return problem(404, "Not scripted");
  };
  let layerMode: "held" | "failed" | undefined;
  const heldLayers: (() => void)[] = [];
  let holdPut = false;
  const heldPuts: ((answer?: () => Response) => void)[] = [];
  let next: { answer: Answer; writesLater: boolean } | undefined;
  const lateWrites: (() => void)[] = [];
  let sourcesFail = false;
  const fetchMock = vi.fn((path: string, init?: RequestInit): Promise<Response> => {
    if (init?.method === "PUT" && next) {
      // The UI hears `answer` now; a late write lands only when `commitLate` runs.
      const { answer, writesLater } = next;
      next = undefined;
      if (writesLater) lateWrites.push(() => void route(path, init));
      const heard = answer();
      if (heard === "drop") return Promise.reject(new TypeError("Failed to fetch"));
      return Promise.resolve(heard);
    }
    if (init?.method === "PUT" && holdPut) {
      return new Promise((resolve) =>
        heldPuts.push((answer) => resolve(answer ? answer() : route(path, init))),
      );
    }
    if (/^\/api\/v2\/plans\/\d+\/layers$/.test(path) && !init?.method && layerMode) {
      if (layerMode === "failed") return Promise.resolve(problem(503, "Layers unreadable"));
      return new Promise((resolve) => heldLayers.push(() => resolve(route(path, init))));
    }
    if (path === "/api/v1/sources" && sourcesFail) {
      return Promise.resolve(problem(500, "Library unreadable"));
    }
    return Promise.resolve(route(path, init));
  });
  return {
    fetchMock,
    basePuts,
    /** Sets Build 1000's base without this UI, as another window would. */
    setBaseElsewhere: (name: string) => setBase(1000, sources.find((s) => s.name === name)!),
    /** Holds or fails every later read of a Build's layers until `releaseLayers`. */
    holdLayers: () => (layerMode = "held"),
    failLayers: () => (layerMode = "failed"),
    releaseLayers: () => {
      layerMode = undefined;
      for (const answerHeld of heldLayers.splice(0)) answerHeld();
    },
    /**
     * Holds the next PUT before the core reads it. `releasePut()` stores it and answers 200;
     * `releasePut(answer)` answers `answer` and stores nothing.
     */
    holdPut: () => (holdPut = true),
    releasePut: (answer?: () => Response) => {
      holdPut = false;
      for (const answerHeld of heldPuts.splice(0)) answerHeld(answer);
    },
    /** The UI hears `answer` for the next PUT; the core writes it only on `commitLate`. */
    answerLate: (answer: Answer) => (next = { answer, writesLater: true }),
    /** The UI hears `answer` for the next PUT, and the core writes nothing. */
    refuseNext: (answer: Answer) => (next = { answer, writesLater: false }),
    /** The session ends: every core read and write answers 401 until a sign-in. */
    expireSession: () => (signedIn = false),
    /** `/auth/status` says the installation has no owner yet. */
    requireSetup: () => (setupRequired = true),
    commitLate: () => {
      for (const write of lateWrites.splice(0)) write();
    },
    /** The Source list answers 500 until `recoverSources`. */
    failSources: () => (sourcesFail = true),
    recoverSources: () => (sourcesFail = false),
  };
}

function renderAt(path: string, fetchMock: ReturnType<typeof scriptedCore>["fetchMock"]) {
  vi.stubGlobal("fetch", fetchMock);
  const router = createMemoryRouter(routes, { initialEntries: [path] });
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({
    queries: { ...queryClient.getDefaultOptions().queries, retry: false },
  });
  render(<App router={router} queryClient={queryClient} />);
  return Object.assign(router, { queryClient });
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

/** A send happens a microtask or more after the click, so "nothing sent" waits first. */
const settle = () => new Promise((resolve) => setTimeout(resolve, 50));

const tab = (name: string) =>
  within(screen.getByRole("navigation", { name: "Build sections" })).getByRole("link", { name });

/** The form once its mount-time read of the Build has finished. */
async function readyForm() {
  const form = await screen.findByRole("form", { name: "Set base Source" });
  await within(form).findByText("Choose a Source.");
  return form;
}

describe("UI13-03: a Build with no layers names Set base Source", () => {
  it("offers Set base Source on the Sources tab and sends one PUT with expected_base_project_id: null", async () => {
    const core = scriptedCore({ sources: ["Kit A", "Kit B"] });
    renderAt("/builds/1000/sources", core.fetchMock);
    const form = await readyForm();
    expect(form.textContent).toContain("This Build has no layers, so it uses no Sources.");
    const set = within(form).getByRole("button", { name: "Set base Source" });
    expect(set.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(set);
    await settle();
    expect(core.basePuts).toEqual([]);
    fireEvent.change(within(form).getByLabelText("Base Source"), { target: { value: "2" } });
    expect(set.getAttribute("aria-disabled")).toBeNull();
    fireEvent.click(set);
    const table = await screen.findByRole("table", { name: "Build Sources" });
    expect(within(table).getByRole("rowheader", { name: "Kit B" })).toBeTruthy();
    expect(core.basePuts).toEqual([{ project_id: 2, expected_base_project_id: null }]);
    const [, init] = core.fetchMock.mock.calls.find(([, i]) => i?.method === "PUT")!;
    expect(init?.redirect).toBe("manual");
  });

  it("Overview with no layers links to the Sources tab's form", async () => {
    const core = scriptedCore({ sources: ["Kit A"] });
    renderAt("/builds/1000", core.fetchMock);
    fireEvent.click(await screen.findByRole("link", { name: "Choose its base Source" }));
    await readyForm();
  });

  it("with an empty Library it leads to Library", async () => {
    const core = scriptedCore();
    renderAt("/builds/1000/sources", core.fetchMock);
    const form = await screen.findByRole("form", { name: "Set base Source" });
    fireEvent.click(await within(form).findByRole("link", { name: "Add a Source in Library" }));
    await screen.findByRole("heading", { level: 1, name: "Library" });
  });

  it("on 409 conflict, reports a base is already set and reads the Build again to show it", async () => {
    const core = scriptedCore({ sources: ["Kit A", "Kit B"] });
    renderAt("/builds/1000/sources", core.fetchMock);
    const form = await readyForm();
    fireEvent.change(within(form).getByLabelText("Base Source"), { target: { value: "2" } });
    core.setBaseElsewhere("Kit A");
    core.holdLayers();
    fireEvent.click(within(form).getByRole("button", { name: "Set base Source" }));
    expect(await screen.findByText(/A base Source is already set on this Build\. Reading the Build again\./)).toBeTruthy();
    expect(screen.queryByRole("form")).toBeNull();
    core.releaseLayers();
    expect(within(await screen.findByRole("table", { name: "Build Sources" })).getByRole("rowheader", { name: "Kit A" })).toBeTruthy();
    expect(core.basePuts).toEqual([{ project_id: 2, expected_base_project_id: null }]);
  });

  it("on 409 followed by a failed re-read, shows conflict alert and Read again", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const core = scriptedCore({ sources: ["Kit A", "Kit B"] });
    renderAt("/builds/1000/sources", core.fetchMock);
    const form = await readyForm();
    fireEvent.change(within(form).getByLabelText("Base Source"), { target: { value: "2" } });
    core.setBaseElsewhere("Kit A");
    core.failLayers();
    fireEvent.click(within(form).getByRole("button", { name: "Set base Source" }));
    await vi.advanceTimersByTimeAsync(10_000);
    const region = await screen.findByRole("region", { name: "Base Source" });
    expect((await within(region).findByRole("alert")).textContent).toBe("A base Source is already set on this Build.");
    expect(within(region).getByText("Could not read the Build again. Press Read again to see whether the base Source was set.")).toBeTruthy();
    core.releaseLayers();
    fireEvent.click(within(region).getByRole("button", { name: "Read again" }));
    expect(within(await screen.findByRole("table", { name: "Build Sources" })).getByRole("rowheader", { name: "Kit A" })).toBeTruthy();
  });

  it("a delayed first write (502 at UI) blocks a second send via core 409", async () => {
    const core = scriptedCore({ sources: ["Kit A", "Kit B"] });
    renderAt("/builds/1000/sources", core.fetchMock);
    const form = await readyForm();
    fireEvent.change(within(form).getByLabelText("Base Source"), { target: { value: "1" } });
    core.answerLate(() => problem(502, "Bad Gateway"));
    fireEvent.click(within(form).getByRole("button", { name: "Set base Source" }));
    const again = await screen.findByRole("form", { name: "Set base Source" });
    expect((await within(again).findByRole("alert")).textContent).toBe("Bad Gateway");
    core.commitLate();
    fireEvent.change(within(again).getByLabelText("Base Source"), { target: { value: "2" } });
    fireEvent.click(within(again).getByRole("button", { name: "Set base Source" }));
    expect(within(await screen.findByRole("table", { name: "Build Sources" })).getByRole("rowheader", { name: "Kit A" })).toBeTruthy();
    expect(core.basePuts).toEqual([{ project_id: 1, expected_base_project_id: null }, { project_id: 2, expected_base_project_id: null }]);
  });
});

// Leaving the Sources tab and coming back keeps in-flight state and re-reads layers before opening the form.
describe("Set base Source after leaving the Sources tab and coming back", () => {
  it("shows the committed base from the PUT's answer while the re-read is held", async () => {
    const core = scriptedCore({ sources: ["Kit A", "Kit B"] });
    renderAt("/builds/1000/sources", core.fetchMock);
    const form = await readyForm();
    fireEvent.change(within(form).getByLabelText("Base Source"), { target: { value: "2" } });
    core.holdLayers();
    fireEvent.click(within(form).getByRole("button", { name: "Set base Source" }));
    await waitFor(() => expect(core.basePuts).toEqual([{ project_id: 2, expected_base_project_id: null }]));

    fireEvent.click(tab("Overview"));
    expect(await screen.findByText("Kit B")).toBeTruthy();
    fireEvent.click(tab("Sources"));
    const table = await screen.findByRole("table", { name: "Build Sources" });
    expect(within(table).getByRole("rowheader", { name: "Kit B" })).toBeTruthy();
    expect(screen.queryByRole("form", { name: "Set base Source" })).toBeNull();

    core.releaseLayers();
    await settle();
    expect(screen.queryByRole("form", { name: "Set base Source" })).toBeNull();
    expect(core.basePuts).toEqual([{ project_id: 2, expected_base_project_id: null }]);
  });

  const returns: [string, (router: ReturnType<typeof renderAt>) => Promise<void>][] = [
    [
      "Overview and back",
      async () => {
        fireEvent.click(tab("Overview"));
        await screen.findByRole("link", { name: "Choose its base Source" });
        fireEvent.click(tab("Sources"));
      },
    ],
    [
      "leaving the Build and coming back",
      async (router) => {
        await act(() => router.navigate("/library"));
        await screen.findByRole("heading", { level: 1, name: "Library" });
        await act(() => router.navigate("/builds/1000/sources"));
      },
    ],
    [
      "Back then Forward",
      async (router) => {
        await act(() => router.navigate("/builds/1000"));
        await act(() => router.navigate("/builds/1000/sources"));
        await act(() => router.navigate(-1));
        await screen.findByRole("link", { name: "Choose its base Source" });
        await act(() => router.navigate(1));
      },
    ],
  ];
  it.each(returns)(
    "with the first PUT held, %s shows no form; a 200 release then shows the base table",
    async (_, go) => {
      const core = scriptedCore({ sources: ["Kit A", "Kit B"] });
      const router = renderAt("/builds/1000/sources", core.fetchMock);
      const form = await readyForm();
      fireEvent.change(within(form).getByLabelText("Base Source"), { target: { value: "2" } });
      core.holdPut();
      fireEvent.click(within(form).getByRole("button", { name: "Set base Source" }));
      await waitFor(() => expect(putCount(core)).toBe(1));

      await go(router);
      expect(await screen.findByText("Setting the base Source.")).toBeTruthy();
      await settle();
      expect(screen.queryByRole("form", { name: "Set base Source" })).toBeNull();
      expect(screen.getByText("Setting the base Source.")).toBeTruthy();
      expect(putCount(core)).toBe(1);

      core.releasePut();
      const table = await screen.findByRole("table", { name: "Build Sources" });
      expect(within(table).getByRole("rowheader", { name: "Kit B" })).toBeTruthy();
      expect(putCount(core)).toBe(1);
    },
  );

  it.each(
    returns.slice(0, 2).flatMap(([how, go]) => [[how, 404, go] as const, [how, 400, go] as const]),
  )("after %s, a core %s refusal of the held PUT shows its reason on the returned form", async (_, status, go) => {
    const gone = "That Source is no longer in the Library. Choose another.";
    const core = scriptedCore({ sources: ["Kit A", "Kit B"] });
    const router = renderAt("/builds/1000/sources", core.fetchMock);
    const form = await readyForm();
    fireEvent.change(within(form).getByLabelText("Base Source"), { target: { value: "2" } });
    core.holdPut();
    fireEvent.click(within(form).getByRole("button", { name: "Set base Source" }));
    await go(router);
    core.releasePut(() => problem(status, "Project not found"));
    expect(within(await readyForm()).getByRole("alert").textContent).toBe(gone);
    expect(putCount(core)).toBe(1);
    await act(() => router.navigate("/builds/1001/sources"));
    await readyForm();
    expect(screen.queryByText(gone)).toBeNull();
    await act(() => router.navigate("/builds/1000/sources"));
    const back = await readyForm();
    expect(within(back).getByRole("alert").textContent).toBe(gone);
    fireEvent.change(within(back).getByLabelText("Base Source"), { target: { value: "1" } });
    expect(screen.queryByText(gone)).toBeNull();
  });

  it("reads the Build again on return before it opens, so a base set elsewhere is kept", async () => {
    const core = scriptedCore({ sources: ["Kit A", "Kit B"] });
    renderAt("/builds/1000/sources", core.fetchMock);
    await readyForm();
    fireEvent.click(tab("Overview"));
    await screen.findByRole("link", { name: "Choose its base Source" });

    core.setBaseElsewhere("Kit A");
    core.holdLayers();
    fireEvent.click(tab("Sources"));
    expect(await screen.findByText("Reading the Build again.")).toBeTruthy();
    await settle();
    expect(screen.queryByRole("form")).toBeNull();
    expect(core.basePuts).toEqual([]);

    core.releaseLayers();
    const table = await screen.findByRole("table", { name: "Build Sources" });
    expect(within(table).getByRole("rowheader", { name: "Kit A" })).toBeTruthy();
    expect(core.basePuts).toEqual([]);
  });
});

const putCount = (core: ReturnType<typeof scriptedCore>) =>
  core.fetchMock.mock.calls.filter(([, init]) => init?.method === "PUT").length;

describe("Set base Source with real loopback redirect servers", () => {
  let servers: Awaited<ReturnType<typeof redirectServers>>;
  beforeAll(async () => {
    servers = await redirectServers({
      profile_id: 1000,
      layers: [{ id: 10000, layer_order: 0, layer_type: "base", project_id: 1, project_name: "Kit A" }],
    });
  });
  afterAll(() => servers.close());

  it.each([307, 308] as const)(
    "a %i on Set base and on the follow-up layers read fails closed and never trusts the redirected base",
    async (status) => {
      servers.redirectWith(status);
      const core = scriptedCore({ sources: ["Kit A", "Kit B"] });
      let redirectReads = false;
      const page = vi.fn((path: string, init?: RequestInit) => {
        if (path === "/api/v2/plans/1000/layers/base" && init?.method === "PUT") {
          redirectReads = true;
          return servers.forward(path, init);
        }
        if (redirectReads && path === "/api/v2/plans/1000/layers") return servers.forward(path, init);
        return core.fetchMock(path, init);
      });
      renderAt("/builds/1000/sources", page);
      const form = await readyForm();
      fireEvent.change(within(form).getByLabelText("Base Source"), { target: { value: "1" } });
      fireEvent.click(within(form).getByRole("button", { name: "Set base Source" }));
      const region = await screen.findByRole("region", { name: "Base Source" });
      expect(
        await within(region).findByText(
          "Could not read the Build again. Press Read again to see whether the base Source was set.",
        ),
      ).toBeTruthy();
      expect(within(region).getByRole("button", { name: "Read again" })).toBeTruthy();
      expect(screen.queryByRole("table", { name: "Build Sources" })).toBeNull();
      expect(screen.queryByRole("form", { name: "Set base Source" })).toBeNull();
      expect(servers.first).toEqual(["PUT /api/v2/plans/1000/layers/base", "GET /api/v2/plans/1000/layers"]);
      expect(servers.destination).toEqual([]);
    },
  );
});

describe("Set base Source with a failed Source list", () => {
  it("offers Try again, sends nothing, and sends one PUT after the list loads", async () => {
    const core = scriptedCore({ sources: ["Kit A", "Kit B"] });
    core.failSources();
    renderAt("/builds/1000/sources", core.fetchMock);
    const form = await screen.findByRole("form", { name: "Set base Source" });
    const retry = await within(form).findByRole("button", { name: "Try again" });
    expect(within(form).getByText(/^Could not load the Library's Sources: /)).toBeTruthy();
    fireEvent.click(within(form).getByRole("button", { name: "Set base Source" }));
    await settle();
    expect(core.basePuts).toEqual([]);

    core.recoverSources();
    fireEvent.click(retry);
    fireEvent.change(await within(form).findByLabelText("Base Source"), { target: { value: "1" } });
    fireEvent.click(within(form).getByRole("button", { name: "Set base Source" }));
    await waitFor(() => expect(core.basePuts).toEqual([{ project_id: 1, expected_base_project_id: null }]));
  });
});

describe("refusalText", () => {
  it("puts the core's Project wording in the UI's words", () => {
    expect(refusalText("Project not found")).toBe(
      "That Source is no longer in the Library. Choose another.",
    );
    expect(refusalText('Source "Kit" is already attached to this build')).toBe(
      "That Source is already on this Build. Choose another.",
    );
    expect(refusalText("Request is invalid")).toBe("Request is invalid");
  });
});
