import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { fetchCore } from "../core/client";
import { routes } from "../routes";

/** Where the app went by loading a page afresh, which jsdom cannot do. */
const loaded = vi.hoisted(() => vi.fn<(address: string) => void>());
vi.mock("./leave", () => ({ leaveTo: loaded }));

const json = (body: unknown, status = 200) => Response.json(body, { status });
const BUILD = {
  id: 2,
  name: "Enclosure",
  accepted_progress: { kind: "empty" },
  freshness: { status: "unavailable", code: "not_accepted" },
  archived_at: null,
  build_stale: false,
  customer: null,
  due_date: null,
  last_used_at: null,
  order_number: null,
  part_count: 0,
  special_request: null,
};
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
const NOTE = {
  id: "note-a",
  build_id: 2,
  build_name: "Enclosure",
  body: "Check the fit.",
  created_at: "2026-11-27T16:00:00.000Z",
};

const SPOOLS = {
  id: "s1",
  kind: "spoolman",
  name: "Spools",
  enabled: true,
  base_url: "http://spoolman.test:7912",
  username: null,
  has_api_key: false,
  has_password: false,
  revision: "fixture-revision",
};

afterEach(() => {
  cleanup();
  loaded.mockClear();
  vi.unstubAllGlobals();
});

/** The app at `path` on a core whose session can end, after which it refuses everything. */
function openApp(path: string, integrations: unknown[] = []) {
  let signedIn = true;
  let refuseWrite = false;
  let loseWrite = false;
  const sent: string[] = [];
  const answers: Record<string, unknown> = {
    "/api/v2/board/builds": { builds: [BUILD] },
    "/api/v2/board/notes": { notes: [], imported_posts: [] },
    "/api/v2/plans": { profiles: [BUILD] },
    "/api/v2/library/projects": { projects: [] },
    "/api/v2/printers": { printers: [] },
    "/api/v2/first-run": {
      data_state: "fresh",
      import_summary: null,
      sharing_off: true,
      explicit_listener: false,
    },
    "/api/v2/integrations": { integrations },
    "/api/v1/sources": { sources: [] },
    "/api/v1/sources/activity?limit=100": { events: [] },
  };
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init?: RequestInit) => {
      if (url === "/health") return json(HEALTH);
      sent.push(`${init?.method ?? "GET"} ${url}`);
      if (loseWrite && init?.method === "POST") {
        loseWrite = signedIn = false;
        throw new TypeError("Failed to fetch");
      }
      const refused = refuseWrite && init?.method === "POST";
      if (refused) refuseWrite = false;
      if (!signedIn || refused) return json({ detail: "refused" }, 401);
      if (init?.method === "POST") return json(NOTE);
      return url in answers ? json(answers[url]) : json({}, 503);
    }),
  );
  const router = createMemoryRouter(routes, { initialEntries: [path] });
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({
    ...queryClient.getDefaultOptions(),
    queries: { ...queryClient.getDefaultOptions().queries, retry: false, retryDelay: 0 },
  });
  render(<App router={router} queryClient={queryClient} />);
  return {
    sent,
    path: () => router.state.location.pathname,
    next: () => new URLSearchParams(router.state.location.search).get("next"),
    go: (to: string) => act(() => router.navigate(to)),
    /** The session ends, and nothing is read before the user's next change. */
    endSessionUnseen: () => {
      signedIn = false;
    },
    /** The session ends, and a read finds out while the user is on the page. */
    endSession: async () => {
      signedIn = false;
      await act(async () => {
        await queryClient.invalidateQueries({ queryKey: ["core"] });
        await new Promise((settled) => setTimeout(settled, 30));
      });
    },
    /** Refuses the next write only, as when the user signs in elsewhere right after it. */
    refuseNextWrite: () => {
      refuseWrite = true;
    },
    /** Loses the answer to the next write, and the session ends before anything else is read. */
    loseNextWrite: () => {
      loseWrite = true;
    },
    signInElsewhere: () => {
      signedIn = true;
    },
  };
}

const type = (box: HTMLElement, value: string) => fireEvent.input(box, { target: { value } });
const NOT_SAVED = /^You were signed out/;
const SIGNED_OUT =
  "You were signed out. Copy any text you have not saved before you sign in. What this page shows may be out of date, so after you sign in, check your last change before you repeat it.";
const note = async () => {
  const add = await screen.findByRole<HTMLButtonElement>("button", { name: "Add note" });
  await waitFor(() => expect(add.disabled).toBe(false));
  fireEvent.click(add);
  await screen.findByRole("option", { name: "Enclosure" });
  fireEvent.change(screen.getByRole("combobox", { name: "Build" }), { target: { value: "2" } });
  return screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Note" });
};

describe("typed text when the session ends", () => {
  it("keeps a half-typed Board note, says so, and links to sign-in", async () => {
    const app = openApp("/board");
    const box = await note();
    type(box, "Check the fi");
    await app.endSession();
    expect(app.path()).toBe("/board");
    expect(box.isConnected && box.value).toBe("Check the fi");
    expect(screen.getByText(NOT_SAVED).textContent).toBe(SIGNED_OUT);
    expect(screen.queryByRole("button", { name: "Sign out" })).toBeNull();
    fireEvent.click(screen.getByRole("link", { name: "sign in" }));
    await waitFor(() => expect(loaded).toHaveBeenCalledWith("/login?next=%2Fboard"));
  });

  it("keeps the name in Create Build, and says so in the dialog", async () => {
    const app = openApp("/builds");
    fireEvent.click(await screen.findByRole("button", { name: "Create Build" }));
    const dialog = await screen.findByRole("dialog");
    const box = within(dialog).getByRole<HTMLInputElement>("textbox", { name: "Name" });
    type(box, "Printer enclos");
    await app.endSession();
    expect(app.path()).toBe("/builds");
    expect(box.isConnected && box.value).toBe("Printer enclos");
    expect(within(dialog).getByRole("alert").textContent).toBe(SIGNED_OUT);
    expect(within(dialog).getByText("You were signed out.")).toBeTruthy();
  });

  it("does not say that a Build was not created when the session had ended: it can be", async () => {
    const app = openApp("/builds");
    fireEvent.click(await screen.findByRole("button", { name: "Create Build" }));
    const dialog = within(await screen.findByRole("dialog"));
    type(dialog.getByRole("textbox", { name: "Name" }), "Printer enclosure");
    fireEvent.change(dialog.getByRole("textbox", { name: "Name" }), {
      target: { value: "Printer enclosure" },
    });
    app.endSessionUnseen();
    fireEvent.click(dialog.getByRole("button", { name: "Create" }));
    await dialog.findByText(/^Could not confirm the Build was created/);
    expect(app.path()).toBe("/builds");
  });

  it("still says that a Build may have been created when Create is pressed again", async () => {
    const app = openApp("/builds");
    fireEvent.click(await screen.findByRole("button", { name: "Create Build" }));
    const dialog = within(await screen.findByRole("dialog"));
    const name = dialog.getByRole("textbox", { name: "Name" });
    type(name, "Printer enclosure");
    fireEvent.change(name, { target: { value: "Printer enclosure" } });
    const create = dialog.getByRole<HTMLButtonElement>("button", { name: "Create" });
    app.sent.length = 0;
    app.loseNextWrite();
    fireEvent.click(create);
    await dialog.findByText(/^Could not confirm the Build was created/);
    fireEvent.click(create);
    await act(() => new Promise((settled) => setTimeout(settled, 30)));
    expect(dialog.getByText(/^Could not confirm the Build was created/)).toBeTruthy();
    expect(app.sent.filter((sent) => sent.startsWith("POST"))).toHaveLength(1);
  });

  it("opens sign-in at once when a removal is refused, and sends it once", async () => {
    const app = openApp("/settings", [SPOOLS]);
    fireEvent.click(await screen.findByRole("button", { name: "Remove Spools" }));
    app.endSessionUnseen();
    app.sent.length = 0;
    fireEvent.click(await screen.findByRole("button", { name: "Remove Spoolman" }));
    await waitFor(() => expect(app.path()).toBe("/login"));
    expect(app.next()).toBe("/settings");
    expect(app.sent.filter((sent) => sent.startsWith("DELETE"))).toHaveLength(1);
  });

  it("keeps a printer being added in Settings", async () => {
    const app = openApp("/settings");
    const add = await screen.findByRole("button", { name: "Add a printer" });
    await waitFor(() => expect(add.getAttribute("aria-disabled")).toBeNull());
    fireEvent.click(add);
    const dialog = await screen.findByRole("dialog", { name: "Add a printer" });
    const box = within(dialog).getByLabelText<HTMLInputElement>("Address");
    type(box, "http://192.0.2.10");
    await app.endSession();
    expect(app.path()).toBe("/settings");
    expect(box.isConnected && box.value).toBe("http://192.0.2.10");
    expect(within(dialog).getByText(NOT_SAVED).textContent).toBe(SIGNED_OUT);
  });

  it("opens sign-in at once when the user typed nothing here, only on the page before", async () => {
    const app = openApp("/board");
    type(await note(), NOTE.body);
    await app.go("/builds");
    await screen.findByRole("heading", { name: "Builds" });
    await app.endSession();
    expect(app.path()).toBe("/login");
  });

  it("guesses nothing about what is saved: once typed on, the page stays", async () => {
    const app = openApp("/board");
    type(await note(), NOTE.body);
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));
    await waitFor(() => expect(screen.queryByRole("textbox", { name: "Note" })).toBeNull());
    await app.endSession();
    expect(app.path()).toBe("/board");
    expect(screen.getByText(NOT_SAVED).textContent).toBe(SIGNED_OUT);
  });

  it("keeps a note whose own save is refused", async () => {
    const app = openApp("/board");
    const box = await note();
    type(box, NOTE.body);
    app.endSessionUnseen();
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));
    expect((await screen.findByText(NOT_SAVED)).textContent).toBe(SIGNED_OUT);
    expect(app.path()).toBe("/board");
    expect(box.isConnected && box.value).toBe(NOTE.body);
  });

  it("still says that a note may be saved when Save note is pressed again", async () => {
    const app = openApp("/board");
    type(await note(), NOTE.body);
    app.sent.length = 0;
    app.loseNextWrite();
    const save = screen.getByRole<HTMLButtonElement>("button", { name: "Save note" });
    fireEvent.click(save);
    const form = within(screen.getByRole("form", { name: "New Build note" }));
    await form.findByText("Failed to fetch");
    await screen.findByText(NOT_SAVED);
    await waitFor(() => expect(save.disabled).toBe(false));
    fireEvent.click(save);
    await act(() => new Promise((settled) => setTimeout(settled, 30)));
    expect(form.getByRole("alert").textContent).toBe("Failed to fetch");
    expect(app.sent.filter((sent) => sent.startsWith("POST"))).toHaveLength(1);
  });

  const REFUSED = "refused";
  const LOST = "Failed to fetch";
  it.each<[string, string, string, (box: HTMLElement, save: () => Promise<void>) => unknown]>([
    ["a space was added to it", "lose", LOST, (box) => type(box, `${NOTE.body} `)],
    [
      "another note was tried between",
      "lose",
      LOST,
      async (box, save) => {
        type(box, "Something else.");
        await save();
        type(box, NOTE.body);
      },
    ],
    ["the core refused it", "refuse", REFUSED, () => undefined],
  ])("does not say that nothing was sent of a note when %s", async (_, first, said, between) => {
    const app = openApp("/board");
    const box = await note();
    type(box, NOTE.body);
    app.sent.length = 0;
    if (first === "lose") app.loseNextWrite();
    else app.endSessionUnseen();
    const button = screen.getByRole<HTMLButtonElement>("button", { name: "Save note" });
    const save = async () => {
      await waitFor(() => expect(button.disabled).toBe(false));
      fireEvent.click(button);
      await act(() => new Promise((settled) => setTimeout(settled, 30)));
    };
    await save();
    await screen.findByText(NOT_SAVED);
    await between(box, save);
    await save();
    const form = within(screen.getByRole("form", { name: "New Build note" }));
    expect(form.getByRole("alert").textContent).toBe(said);
    expect(app.sent.filter((sent) => sent.startsWith("POST"))).toHaveLength(1);
  });

  it("stays signed in when an old pairing code is refused after a password was accepted", async () => {
    const app = openApp("/builds");
    await screen.findByRole("heading", { name: "Builds" });
    app.endSessionUnseen();
    await expect(fetchCore("/auth/pairing-codes/redeem", { method: "POST" })).rejects.toThrow(
      "401",
    );
    app.signInElsewhere();
    await fetchCore("/api/v2/plans");
    expect(app.path()).toBe("/builds");
  });

  it("keeps text that is in the dialog but not on screen", async () => {
    const app = openApp("/library");
    fireEvent.click(await screen.findByRole("button", { name: "Add Source" }));
    const dialog = within(await screen.findByRole("dialog", { name: "Add Source" }));
    const kind = (name: string) => fireEvent.click(dialog.getByRole("radio", { name }));
    const url = () => dialog.getByRole<HTMLInputElement>("textbox", { name: "Repository URL" });
    kind("GitHub repository");
    type(url(), "https://github.com/owner/kit");
    kind("ZIP archive");
    await app.endSession();
    expect(app.path()).toBe("/library");
    kind("GitHub repository");
    expect(url().value).toBe("https://github.com/owner/kit");
  });

  it.each(["/Library/1", "/%6Cibrary/1"])(
    "keeps a dialog that stays open when the address goes from %s back to Library",
    async (typed) => {
      const app = openApp(typed);
      fireEvent.click(await screen.findByRole("button", { name: "Add Source" }));
      const dialog = within(await screen.findByRole("dialog", { name: "Add Source" }));
      const name = dialog.getByRole<HTMLInputElement>("textbox", { name: "Name" });
      type(name, "Printer kit");
      await app.go("/library");
      await app.endSession();
      expect(app.path()).toBe("/library");
      expect(name.isConnected && name.value).toBe("Printer kit");
    },
  );

  it("sends nothing more, also after signing in elsewhere, where the data can be another's", async () => {
    const app = openApp("/board");
    const box = await note();
    type(box, NOTE.body);
    await app.endSession();
    app.signInElsewhere();
    app.sent.length = 0;
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));
    for (const retry of screen.queryAllByRole("button", { name: "Retry" })) fireEvent.click(retry);
    await act(() => new Promise((settled) => setTimeout(settled, 30)));
    expect(app.sent).toEqual([]);
    expect(screen.getByText(NOT_SAVED).textContent).toBe(SIGNED_OUT);
    expect(box.isConnected && box.value).toBe(NOTE.body);
  });

  it("sends nothing more after a refused save, also when the user signs in elsewhere at once", async () => {
    const app = openApp("/board");
    const box = await note();
    type(box, NOTE.body);
    app.refuseNextWrite();
    app.sent.length = 0;
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));
    await screen.findByText(NOT_SAVED);
    expect(app.sent).toEqual(["POST /api/v2/board/notes"]);
    app.sent.length = 0;
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));
    await act(() => new Promise((settled) => setTimeout(settled, 30)));
    expect(app.sent).toEqual([]);
    expect(box.isConnected && box.value).toBe(NOTE.body);
  });

  it("sends nothing more from before a refusal behind the sign-in screens", async () => {
    const app = openApp("/forgot-password");
    await act(() => new Promise((settled) => setTimeout(settled, 30)));
    app.sent.length = 0;
    const retry = () => fetchCore("/api/v2/checkoff", { method: "PUT" });
    app.endSessionUnseen();
    // A wrong password is no end of a session.
    await expect(fetchCore("/auth/login", { method: "POST" })).rejects.toThrow("401");
    await expect(retry()).rejects.toThrow("401");
    app.signInElsewhere();
    await expect(retry()).rejects.toThrow("this try was not sent");
    expect(app.sent).toEqual(["POST /auth/login", "PUT /api/v2/checkoff"]);
    await app.go("/builds");
    expect(loaded.mock.calls).toEqual([["/builds"]]);
  });

  it("comes back to the first-run step the user is on now", async () => {
    const app = openApp("/first-run?step=printer");
    type(await screen.findByLabelText("Address"), "192.0.2.10");
    await app.endSession();
    const link = () => screen.getByRole("link", { name: "sign in" }).getAttribute("href");
    expect(decodeURIComponent(link()!)).toContain("step=printer");
    await app.go("/first-run?step=plate");
    expect(decodeURIComponent(link()!)).toContain("step=plate");
  });

  it("loads sign-in afresh when the user leaves, and still sends nothing", async () => {
    const app = openApp("/board");
    const box = await note();
    type(box, NOTE.body);
    await app.endSession();
    expect(box.isConnected && screen.getByText(NOT_SAVED).textContent).toBe(SIGNED_OUT);
    expect(loaded).not.toHaveBeenCalled();
    app.signInElsewhere();
    app.sent.length = 0;
    await app.go("/builds?view=board");
    await act(() => new Promise((settled) => setTimeout(settled, 30)));
    expect(loaded.mock.calls).toEqual([["/login?next=%2Fbuilds%3Fview%3Dboard"]]);
    expect(app.sent).toEqual([]);
  });

  const spoolman = async () => {
    await screen.findByText("No integrations yet.");
    fireEvent.click(screen.getByRole("button", { name: "Add Spoolman" }));
    const dialog = within(await screen.findByRole("dialog", { name: "Add Spoolman" }));
    const url = dialog.getByLabelText<HTMLInputElement>("Base URL");
    type(dialog.getByLabelText("Name"), "Spools");
    type(url, "http://192.0.2.20:7912");
    const save = () => fireEvent.click(dialog.getByRole("button", { name: "Save Spoolman" }));
    return { dialog, url, save };
  };

  it("keeps what was typed when a save is pressed on a kept page, and says it was not sent", async () => {
    const app = openApp("/settings");
    const { dialog, url, save } = await spoolman();
    await app.endSession();
    save();
    await dialog.findByText("You were signed out, so this try was not sent.");
    expect(url.isConnected && url.value).toBe("http://192.0.2.20:7912");
  });

  it("keeps a Spoolman server the gateway refused, and sends it once", async () => {
    const app = openApp("/settings");
    const { dialog, url, save } = await spoolman();
    app.refuseNextWrite();
    app.sent.length = 0;
    save();
    await dialog.findByText(NOT_SAVED);
    await dialog.findByText("refused");
    save();
    await dialog.findByText("You were signed out, so this try was not sent.");
    expect(app.sent).toEqual(["POST /api/v2/integrations"]);
    expect(url.isConnected && url.value).toBe("http://192.0.2.20:7912");
  });
});
