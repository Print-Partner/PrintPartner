import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { routes } from "../routes";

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

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

/** The app at `path` on a core whose session can end, after which it refuses everything. */
function openApp(path: string) {
  let signedIn = true;
  let held: { path: string; land?: (answer: Response) => void } | null = null;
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
    "/api/v2/integrations": { integrations: [] },
    "/api/v1/sources": { sources: [] },
    "/api/v1/sources/activity?limit=100": { events: [] },
  };
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init?: RequestInit) => {
      if (url === "/health") return json(HEALTH);
      if (held && !held.land && !init?.method && url.startsWith(held.path)) {
        const hold = held;
        return new Promise<Response>((land) => (hold.land = land));
      }
      if (!signedIn) return json({ detail: "refused" }, 401);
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
    path: () => router.state.location.pathname,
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
    /** Holds the next read of `path` until the test gives its answer. */
    holdNext: (path: string) => {
      const hold: NonNullable<typeof held> = (held = { path });
      return Object.assign((answer: Response) => hold.land!(answer), {
        waiting: () => hold.land !== undefined,
      });
    },
    signInElsewhere: () => {
      signedIn = true;
    },
  };
}

const type = (box: HTMLElement, value: string) => fireEvent.input(box, { target: { value } });
const NOT_SAVED = /^You were signed out/;
const SIGNED_OUT = "You were signed out. Copy any text you have not saved before you sign in.";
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
    fireEvent.click(screen.getByRole("link", { name: "sign in" }));
    await waitFor(() => expect(app.path()).toBe("/login"));
    expect(screen.queryByText(NOT_SAVED)).toBeNull();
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

  it("keeps a dialog that stays open when the address goes from a Source back to Library", async () => {
    const app = openApp("/library/1");
    fireEvent.click(await screen.findByRole("button", { name: "Add Source" }));
    const dialog = within(await screen.findByRole("dialog", { name: "Add Source" }));
    const name = dialog.getByRole<HTMLInputElement>("textbox", { name: "Name" });
    type(name, "Printer kit");
    await app.go("/library");
    await app.endSession();
    expect(app.path()).toBe("/library");
    expect(name.isConnected && name.value).toBe("Printer kit");
  });

  it("goes by the newest request, not by the answer that lands last", async () => {
    const app = openApp("/library");
    fireEvent.click(await screen.findByRole("button", { name: "Add Source" }));
    const dialog = within(await screen.findByRole("dialog", { name: "Add Source" }));
    fireEvent.click(dialog.getByRole("radio", { name: "GitHub repository" }));
    const url = dialog.getByRole("textbox", { name: "Repository URL" });
    const land = app.holdNext("/api/v1/sources/github-branches");
    type(url, "https://github.com/owner/kit");
    fireEvent.blur(url);
    await waitFor(() => expect(land.waiting()).toBe(true));
    await app.endSession();
    expect(dialog.getByText(NOT_SAVED)).toBeTruthy();
    await act(async () => land(json({ branches: ["main"], default_branch: "main" })));
    expect(dialog.getByText(NOT_SAVED)).toBeTruthy();
  });

  it("does not say so when a refused save settles after the user signed in elsewhere", async () => {
    const app = openApp("/board");
    type(await note(), NOTE.body);
    app.endSessionUnseen();
    // Save waits for the notes to be read again, which the user's new session answers.
    const land = app.holdNext("/api/v2/board/notes");
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));
    await waitFor(() => expect(land.waiting()).toBe(true));
    app.signInElsewhere();
    await act(async () => land(json({ notes: [], imported_posts: [] })));
    await act(() => new Promise((settled) => setTimeout(settled, 30)));
    expect(app.path()).toBe("/board");
    expect(screen.queryByText(NOT_SAVED)).toBeNull();
  });

  it("stops saying so once reads work again, as after signing in elsewhere", async () => {
    const app = openApp("/board");
    const box = await note();
    type(box, NOTE.body);
    await app.endSession();
    expect(screen.getByText(NOT_SAVED).textContent).toBe(SIGNED_OUT);
    app.signInElsewhere();
    for (const retry of screen.getAllByRole("button", { name: "Retry" })) fireEvent.click(retry);
    await waitFor(() => expect(screen.queryByText(NOT_SAVED)).toBeNull());
    expect(box.isConnected && box.value).toBe(NOTE.body);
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

  it("does not follow the user to another page", async () => {
    const app = openApp("/board");
    type(await note(), NOTE.body);
    await app.endSession();
    expect(screen.getByText(NOT_SAVED)).toBeTruthy();
    app.signInElsewhere();
    await app.go("/builds");
    await screen.findByRole("heading", { name: "Builds" });
    expect(screen.queryByText(NOT_SAVED)).toBeNull();
  });
});
