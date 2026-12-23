import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { hasTypedText, typedTextSaved } from "./typedText";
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
  const answers: Record<string, unknown> = {
    "/api/v2/board/builds": { builds: [BUILD] },
    "/api/v2/board/notes": { notes: [], imported_posts: [] },
    "/api/v2/plans": { profiles: [BUILD] },
    "/api/v2/library/projects": { projects: [] },
    "/api/v2/printers": { printers: [] },
    "/api/v2/integrations": { integrations: [] },
  };
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init?: RequestInit) => {
      if (url === "/health") return json(HEALTH);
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
    /** The session ends, and a read finds out while the user is on the page. */
    endSession: async () => {
      signedIn = false;
      await act(async () => {
        await queryClient.invalidateQueries({ queryKey: ["core"] });
        await new Promise((settled) => setTimeout(settled, 30));
      });
    },
    signInElsewhere: () => {
      signedIn = true;
    },
  };
}

const type = (box: HTMLElement, value: string) => fireEvent.input(box, { target: { value } });
const NOT_SAVED = /the text you typed is not saved/;
const SIGNED_OUT =
  "You were signed out, and the text you typed is not saved. Copy it before you sign in.";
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
    // Saving is refused too, and keeps the text.
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));
    await act(() => new Promise((settled) => setTimeout(settled, 30)));
    expect(box.isConnected && box.value).toBe("Check the fi");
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

  it.each([
    ["nothing typed", () => {}],
    ["the text removed", (box: HTMLElement) => (type(box, "Check"), type(box, " "))],
  ])("opens sign-in at once with %s", async (_name, typing) => {
    const app = openApp("/board");
    typing(await note());
    await app.endSession();
    expect(app.path()).toBe("/login");
  });

  it("opens sign-in at once when what was typed is saved, or its form closed", async () => {
    const app = openApp("/board");
    type(await note(), NOTE.body);
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));
    await waitFor(() => expect(screen.queryByRole("textbox", { name: "Note" })).toBeNull());
    await app.endSession();
    expect(app.path()).toBe("/login");
  });

  it("counts only text that a saved change held as saved", async () => {
    openApp("/board");
    type(await note(), " Check the fit. ");
    typedTextSaved(undefined);
    typedTextSaved({ item: "job-1", version: 3 });
    typedTextSaved({ body: "Check the fit. Then ship." });
    expect(hasTypedText()).toBe(true);
    typedTextSaved({ changes: [{ body: "Check the fit." }] });
    expect(hasTypedText()).toBe(false);
  });

  it("stops saying so once a change is saved again, as after signing in elsewhere", async () => {
    const app = openApp("/board");
    type(await note(), NOTE.body);
    await app.endSession();
    expect(screen.getByText(NOT_SAVED).textContent).toBe(SIGNED_OUT);
    app.signInElsewhere();
    for (const retry of screen.getAllByRole("button", { name: "Retry" })) fireEvent.click(retry);
    const save = screen.getByRole<HTMLButtonElement>("button", { name: "Save note" });
    await waitFor(() => expect(save.disabled).toBe(false));
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));
    await waitFor(() => expect(screen.queryByText(NOT_SAVED)).toBeNull());
  });
});
