import type { FarmPrinterList, Health } from "@print-partner/rust-client";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { routes } from "../routes";

type Printer = FarmPrinterList["printers"][number];
type Answer = (body: unknown) => Response | Promise<Response>;

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
const problem = (status: number, detail: string, errors?: { pointer: string; detail: string }[]) =>
  json({ status, detail, errors }, status);

const HEALTH: Health = {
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

const printer = (id: string, name: string, integration: Printer["integration"]): Printer => ({
  id,
  name,
  model: "Voron 2.4",
  integration,
  state: { execution: "idle", bed_clear: "clear", display: "ready" },
  reason: null,
  last_heard_at: null,
  progress_percent: null,
  loaded_filaments: [],
});
const VORON = printer("p-1", "Voron", { id: "i-1", kind: "moonraker" });
const VIEW = { id: "i-9", kind: "moonraker", name: "Micron", enabled: true, base_url: "http://micron.test", username: null, has_api_key: true, has_password: false, revision: "fixture-revision" };
const CONFIG = { id: "p-9", name: "Micron", model: "Micron+", bed_width_mm: 180, bed_depth_mm: 180, bed_height_mm: 160, margin_mm: 4, max_filament_slots: 1, integration_id: "i-9" };
const PROBE = { kind: "moonraker", reachable: true, credentials_needed: false, reason: "Printer responded successfully.", capabilities: ["status"] };
const LIST = "GET /api/v2/printers";
const CONNECTIONS = "GET /api/v2/integrations";
// Voron's stored connection: an address and an API key the core never returns.
const STORED = { ...VIEW, id: "i-1", name: "Voron", base_url: "http://voron.test" };

/** A fake core keyed by "METHOD path". It records every write as `[key, body]`. */
function renderPrinters(answers: Record<string, Answer>) {
  const writes: [string, unknown][] = [];
  const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
    const key = `${init?.method ?? "GET"} ${path}`;
    const body: unknown = init?.body ? JSON.parse(init.body as string) : undefined;
    if (!key.startsWith("GET ")) writes.push([key, body]);
    if (key === "GET /health") return json(HEALTH);
    // Every save reads the stored connections first; a core without an answer lists none.
    if (key === CONNECTIONS && !answers[key]) return json({ integrations: [] });
    return (answers[key] ?? (() => problem(500, `no answer for ${key}`)))(body);
  });
  vi.stubGlobal("fetch", fetchMock);
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({ queries: { ...queryClient.getDefaultOptions().queries, retry: false } });
  render(<App router={createMemoryRouter(routes, { initialEntries: ["/settings"] })} queryClient={queryClient} />);
  return writes;
}

const section = () => screen.findByRole("region", { name: "Printers" });
const type = (label: string | RegExp, value: string) =>
  fireEvent.change(screen.getByLabelText(label), { target: { value } });

/** Opens the add form and fills it for a Moonraker printer at `address`. */
async function fillAdd(address: string) {
  const add = await within(await section()).findByRole("button", { name: "Add a printer" });
  await waitFor(() => expect(add.getAttribute("aria-disabled")).toBeNull());
  fireEvent.click(add);
  type("Address", address);
  type("API key (optional)", "moon-key-canary");
  type("Name", "Micron");
  type("Model", "Micron+");
  for (const [side, mm] of [["width", "180"], ["depth", "180"], ["height", "160"]]) type(`Bed ${side} (mm)`, mm);
}
const press = (name: string) => fireEvent.click(screen.getByRole("button", { name }));

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("Printers section states", () => {
  it("shows loading, then the empty state with the add control", async () => {
    let answer: (response: Response) => void = () => {};
    renderPrinters({ [LIST]: () => new Promise<Response>((resolve) => (answer = resolve)) });
    expect(within(await section()).getByText("Loading printers.")).toBeTruthy();
    answer(json({ printers: [] }));
    expect(await screen.findByText("No printers yet. Add one to see it on Farm.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Add a printer" })).toBeTruthy();
  });

  it("lists each printer with its model and connection", async () => {
    renderPrinters({ [LIST]: () => json({ printers: [VORON, printer("p-2", "Annex", null)] }) });
    const rows = within(await section());
    await rows.findByText("Voron");
    expect(rows.getAllByRole("term").map((dt) => dt.textContent)).toEqual(["Voron", "Annex"]);
    expect(rows.getByText("Moonraker")).toBeTruthy();
    expect(rows.getByText("No connection")).toBeTruthy();
  });

  it("names a failed read and reads again on request, keeping the last list when a refresh fails", async () => {
    let failing = true;
    renderPrinters({ [LIST]: () => (failing ? problem(503, "Service unavailable") : json({ printers: [VORON] })) });
    const alert = await within(await section()).findByRole("alert");
    expect(alert.textContent).toContain("Could not load the printers: Service unavailable");
    failing = false;
    press("Reload printers");
    await screen.findByText("Voron");
    // A later refresh fails: the list stays, marked as possibly out of date.
    failing = true;
    press("Delete Voron");
    press("Cancel");
    const stale = await within(await section()).findByRole("alert");
    expect(stale.textContent).toContain("this list may be out of date");
    expect(screen.getByText("Voron")).toBeTruthy();
  });
});

describe("Adding a printer", () => {
  it("saves only after a check, as an integration and then a printer that links it", async () => {
    let printers: Printer[] = [];
    const writes = renderPrinters({
      [LIST]: () => json({ printers }),
      "POST /api/v2/printers/probe": () => json(PROBE),
      "POST /api/v2/integrations": () => json(VIEW),
      "POST /api/v2/printers": () => {
        printers = [printer("p-9", "Micron", { id: "i-9", kind: "moonraker" })];
        return json(CONFIG);
      },
    });
    await fillAdd("http://micron.test");
    // Nothing is saved before the address was checked.
    press("Save printer");
    expect(screen.getByText("Check the address before saving.")).toBeTruthy();
    expect(writes).toEqual([]);
    press("Check address");
    expect(await screen.findByText("The printer answered.")).toBeTruthy();
    press("Save printer");
    expect(await screen.findByText("Added Micron.")).toBeTruthy();
    expect(writes).toEqual([
      ["POST /api/v2/printers/probe", { kind: "moonraker", address: "http://micron.test" }],
      ["POST /api/v2/integrations", { kind: "moonraker", name: "Micron", base_url: "http://micron.test", api_key: "moon-key-canary" }],
      ["POST /api/v2/printers", { name: "Micron", model: "Micron+", bed_width_mm: 180, bed_depth_mm: 180, bed_height_mm: 160, integration_id: "i-9" }],
    ]);
    // The list was read again, and the key is nowhere on the page.
    expect(within(await section()).getByText("Micron")).toBeTruthy();
    expect(document.body.textContent).not.toContain("moon-key-canary");
  });

  it("shows why a check failed and offers to save anyway", async () => {
    const writes = renderPrinters({
      [LIST]: () => json({ printers: [] }),
      "POST /api/v2/printers/probe": () => json({ ...PROBE, kind: null, reachable: false, reason: "Printer probe timed out." }),
      "POST /api/v2/integrations": () => json(VIEW),
      "POST /api/v2/printers": () => json(CONFIG),
    });
    await fillAdd("http://micron.test");
    press("Check address");
    expect(await screen.findByText(/^Printer probe timed out\. You can save it anyway/)).toBeTruthy();
    expect(writes).toHaveLength(1);
    // A changed address needs its own check.
    type("Address", "http://other.test");
    expect(screen.getByText("Check the address before saving.")).toBeTruthy();
    type("Address", "http://micron.test");
    press("Save anyway");
    expect(await screen.findByText("Added Micron.")).toBeTruthy();
    expect(writes.map(([key]) => key)).toEqual(["POST /api/v2/printers/probe", "POST /api/v2/integrations", "POST /api/v2/printers"]);
  });

  it("keeps a saved connection when the printer write fails, then saves only the printer or discards", async () => {
    const writes = renderPrinters({
      [LIST]: () => json({ printers: [] }),
      "POST /api/v2/printers/probe": () => json(PROBE),
      "POST /api/v2/integrations": () => json(VIEW),
      "POST /api/v2/printers": () => problem(409, "The printer limit is reached. Delete one first."),
      "DELETE /api/v2/integrations/i-9": () => json(VIEW),
    });
    await fillAdd("http://micron.test");
    press("Check address");
    await screen.findByText("The printer answered.");
    press("Save printer");
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("The connection was saved, but the printer was not: The printer limit is reached.");
    // Nothing was resent, and Escape does not drop the saved connection.
    expect(writes.map(([key]) => key).slice(1)).toEqual(["POST /api/v2/integrations", "POST /api/v2/printers"]);
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
    expect(screen.getByRole("dialog", { name: "Add a printer" })).toBeTruthy();

    // "Save printer" sends the printer again, not the integration.
    press("Save printer");
    await waitFor(() => expect(writes).toHaveLength(4));
    expect(writes[3][0]).toBe("POST /api/v2/printers");
    // "Discard" deletes the saved integration and closes.
    press("Discard");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(writes[4]).toEqual(["DELETE /api/v2/integrations/i-9", undefined]);
  });
});

describe("A printer write whose answer was lost", () => {
  // The core saved the printer, but the form was told the write failed.
  async function lostAnswer(readable: () => boolean) {
    let printers: Printer[] = [];
    const writes = renderPrinters({
      [LIST]: () => (readable() ? json({ printers }) : problem(503, "Service unavailable")),
      "POST /api/v2/printers/probe": () => json(PROBE),
      "POST /api/v2/integrations": () => json(VIEW),
      "POST /api/v2/printers": () => {
        printers = [printer("p-9", "Micron", { id: "i-9", kind: "moonraker" })];
        return problem(504, "Gateway timeout");
      },
    });
    await fillAdd("http://micron.test");
    press("Check address");
    await screen.findByText("The printer answered.");
    press("Save printer");
    await screen.findByRole("alert");
    return writes;
  }
  const sent = (writes: [string, unknown][]) => writes.map(([key]) => key).slice(1);
  const ONCE = ["POST /api/v2/integrations", "POST /api/v2/printers"];

  it("is not sent again by Save printer when the printer is already listed", async () => {
    const writes = await lostAnswer(() => true);
    press("Save printer");
    expect(await screen.findByText("Micron was saved after all.")).toBeTruthy();
    expect(sent(writes)).toEqual(ONCE);
  });

  it("keeps the connection on Discard when the printer is already listed", async () => {
    const writes = await lostAnswer(() => true);
    press("Discard");
    expect(await screen.findByText(/^Micron was saved after all, so its connection was kept\./)).toBeTruthy();
    expect(sent(writes)).toEqual(ONCE);
  });

  it("sends neither write while the list cannot be read", async () => {
    let readable = true;
    const writes = await lostAnswer(() => readable);
    readable = false;
    for (const choice of ["Discard", "Save printer"]) {
      press(choice);
      await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("Could not check whether the printer was saved"));
    }
    expect(sent(writes)).toEqual(ONCE);
    // The form says to reopen Settings, and can now be closed without a choice.
    expect(screen.getByRole("alert").textContent).toContain("reopen Settings");
    press("Close");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(sent(writes)).toEqual(ONCE);
  });
});

describe("A connection write whose answer was lost", () => {
  const OLD = { ...VIEW, id: "i-old" };
  // The first save's createIntegration answers 504. `before` is what the core listed before
  // it, and `kept` what that create left behind although its answer was lost.
  async function lostCreate(kept: unknown[], before: unknown[] = []) {
    let listed = before;
    let creates = 0;
    const writes = renderPrinters({
      [LIST]: () => json({ printers: [] }),
      [CONNECTIONS]: () => json({ integrations: listed }),
      "POST /api/v2/printers/probe": () => json(PROBE),
      "POST /api/v2/integrations": () => {
        listed = [...before, ...kept];
        return creates++ === 0 ? problem(504, "Gateway timeout") : json(VIEW);
      },
      "POST /api/v2/printers": () => json(CONFIG),
      "DELETE /api/v2/integrations/i-9": () => json(VIEW),
    });
    await fillAdd("http://micron.test");
    press("Check address");
    await screen.findByText("The printer answered.");
    press("Save printer");
    expect((await screen.findByRole("alert")).textContent).toContain("The connection may have been saved");
    return writes;
  }
  const sent = (writes: [string, unknown][]) => writes.map(([key]) => key).slice(1);
  const CREATE = "POST /api/v2/integrations";

  it("is found in the integrations list and used, not created twice", async () => {
    const writes = await lostCreate([VIEW]);
    press("Save printer");
    expect(await screen.findByText("Added Micron.")).toBeTruthy();
    expect(sent(writes)).toEqual([CREATE, "POST /api/v2/printers"]);
    expect(writes[2][1]).toMatchObject({ integration_id: "i-9" });
  });

  it("is found and deleted by Discard", async () => {
    const writes = await lostCreate([VIEW]);
    press("Discard");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(sent(writes)).toEqual([CREATE, "DELETE /api/v2/integrations/i-9"]);
  });

  it("is created again only when the list shows it was not saved", async () => {
    const writes = await lostCreate([]);
    press("Save printer");
    expect(await screen.findByText("Added Micron.")).toBeTruthy();
    expect(sent(writes)).toEqual([CREATE, CREATE, "POST /api/v2/printers"]);
  });

  it("never takes a look-alike connection that was there before the create", async () => {
    // An unlinked connection with the same kind, name and address already existed.
    const writes = await lostCreate([], [OLD]);
    press("Discard");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    // It was not deleted, and nothing but the one create was sent.
    expect(sent(writes)).toEqual([CREATE]);
    cleanup();
    const again = await lostCreate([], [OLD]);
    press("Save printer");
    expect(await screen.findByText("Added Micron.")).toBeTruthy();
    // It was not reused either: the create went out again with the new key.
    expect(sent(again)).toEqual([CREATE, CREATE, "POST /api/v2/printers"]);
    expect(again[2][1]).toMatchObject({ api_key: "moon-key-canary" });
  });

  it("stops when two new connections match, and sends nothing", async () => {
    const writes = await lostCreate([VIEW, { ...VIEW, id: "i-10" }]);
    for (const choice of ["Save printer", "Discard"]) {
      press(choice);
      await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("More than one new connection matches this printer"));
    }
    expect(sent(writes)).toEqual([CREATE]);
    press("Close");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("sends no create when the saved connections cannot be read first", async () => {
    const writes = renderPrinters({
      [LIST]: () => json({ printers: [] }),
      [CONNECTIONS]: () => problem(503, "Service unavailable"),
      "POST /api/v2/printers/probe": () => json(PROBE),
    });
    await fillAdd("http://micron.test");
    press("Check address");
    await screen.findByText("The printer answered.");
    press("Save printer");
    expect((await screen.findByRole("alert")).textContent).toBe("Could not read the saved connections, so nothing was sent: Service unavailable.");
    expect(sent(writes)).toEqual([]);
  });
});

describe("Editing a printer", () => {
  const INVALID = "Request is invalid";
  const RESEND = [{ pointer: "/api_key", detail: "must be sent again when the address changes" }];
  const PRUSA = { ...STORED, kind: "prusalink", username: "maker", has_api_key: false, has_password: true };
  const patched = (body: unknown) => json({ ...STORED, ...(body as object) });

  async function openEdit(answers: Record<string, Answer>, printers = [VORON]) {
    const writes = renderPrinters({ [LIST]: () => json({ printers }), [CONNECTIONS]: () => json({ integrations: [STORED] }), ...answers });
    const edit = await screen.findByRole("button", { name: `Edit ${printers[0].name}` });
    await waitFor(() => expect(edit.getAttribute("aria-disabled")).toBeNull());
    fireEvent.click(edit);
    return { writes, edit, dialog: screen.getByRole("dialog", { name: `Edit ${printers[0].name}` }) };
  }

  it("shows the stored address and whether a key is set, never the key", async () => {
    // The Integrations section on the same page reads the connections too; hold the answer so
    // the dialog opens before it arrives.
    let answer: () => void = () => {};
    const held = new Promise<void>((resolve) => (answer = resolve));
    const { dialog } = await openEdit({ [CONNECTIONS]: () => held.then(() => json({ integrations: [STORED] })) });
    expect(within(dialog).getByText("Loading the connection.")).toBeTruthy();
    answer();
    expect(((await within(dialog).findByLabelText("Address")) as HTMLInputElement).value).toBe("http://voron.test");
    expect((within(dialog).getByLabelText("Name") as HTMLInputElement).value).toBe("Voron");
    expect((within(dialog).getByLabelText("New API key") as HTMLInputElement).value).toBe("");
    expect(within(dialog).getByText("An API key is set. Leave the field empty to keep it.")).toBeTruthy();
    expect(within(dialog).queryByLabelText("Username")).toBeNull();
  });

  it.each([
    ["no connection", printer("p-1", "Voron", null), [STORED], "This printer has no connection. Only its name can be changed."],
    ["a connection that is gone", VORON, [], "This printer's connection cannot be edited here. Only its name can be changed."],
    ["a Bambu connection", printer("p-1", "Voron", { id: "i-1", kind: "bambu" }), [{ ...STORED, kind: "bambu", base_url: null }], "This printer's connection cannot be edited here. Only its name can be changed."],
  ])("lets only the name change for %s", async (_case, shown, integrations, note) => {
    const { writes, dialog } = await openEdit(
      { [CONNECTIONS]: () => json({ integrations }), "PATCH /api/v2/printers/p-1": () => json({ ...CONFIG, id: "p-1", name: "Big Voron" }) },
      [shown],
    );
    expect(await within(dialog).findByText(note)).toBeTruthy();
    expect(within(dialog).queryByLabelText("Address")).toBeNull();
    type("Name", "Big Voron");
    press("Save changes");
    expect(await screen.findByText("Saved Big Voron.")).toBeTruthy();
    expect(writes).toEqual([["PATCH /api/v2/printers/p-1", { name: "Big Voron" }]]);
  });

  it("names a connection that could not be loaded, reads it again on request, and still saves the name", async () => {
    let failing = true;
    const { writes, dialog } = await openEdit({
      [CONNECTIONS]: () => (failing ? problem(503, "Service unavailable") : json({ integrations: [STORED] })),
      "PATCH /api/v2/printers/p-1": () => json({ ...CONFIG, id: "p-1", name: "Big Voron" }),
    });
    expect((await within(dialog).findByRole("alert")).textContent).toContain("Could not load the connection: Service unavailable");
    failing = false;
    press("Reload connection");
    await within(dialog).findByLabelText("Address");
    failing = true;
    type("Name", "Big Voron");
    press("Save changes");
    expect(await screen.findByText("Saved Big Voron.")).toBeTruthy();
    expect(writes).toEqual([["PATCH /api/v2/printers/p-1", { name: "Big Voron" }]]);
  });

  it("sends only what changed: the connection first, then the name", async () => {
    const { writes, dialog } = await openEdit({
      "PATCH /api/v2/integrations/i-1": patched,
      "PATCH /api/v2/printers/p-1": () => json({ ...CONFIG, id: "p-1", name: "Big Voron" }),
    });
    await within(dialog).findByLabelText("Address");
    type("Name", "Big Voron");
    type("Address", "http://voron.test:7126");
    type("New API key", "new-key-canary");
    // The form says why the key is asked for again.
    expect(within(dialog).getByRole("status").textContent).toMatch(/^The address changed, so enter the API key again or remove it/);
    press("Save changes");
    expect(await screen.findByText("Saved Big Voron.")).toBeTruthy();
    expect(writes).toEqual([
      ["PATCH /api/v2/integrations/i-1", { base_url: "http://voron.test:7126", api_key: "new-key-canary" }],
      ["PATCH /api/v2/printers/p-1", { name: "Big Voron" }],
    ]);
    expect(document.body.textContent).not.toContain("new-key-canary");
  });

  it("shows the core's refusal when the address changes without the stored key, and changes nothing", async () => {
    const { writes, dialog } = await openEdit({
      "PATCH /api/v2/integrations/i-1": (body) => ("api_key" in (body as object) ? patched(body) : problem(400, INVALID, RESEND)),
      "PATCH /api/v2/printers/p-1": () => json({ ...CONFIG, id: "p-1", name: "Big Voron" }),
    });
    await within(dialog).findByLabelText("Address");
    type("Name", "Big Voron");
    type("Address", "http://moved.test");
    press("Save changes");
    expect((await within(dialog).findByRole("alert")).textContent).toBe("API key must be sent again when the address changes");
    // The name was not sent: a refused connection change leaves everything as it was.
    expect(writes).toEqual([["PATCH /api/v2/integrations/i-1", { base_url: "http://moved.test" }]]);
    // Removing the stored key is the other way to move the address.
    fireEvent.click(within(dialog).getByLabelText("Remove the stored API key"));
    press("Save changes");
    expect(await screen.findByText("Saved Big Voron.")).toBeTruthy();
    expect(writes.slice(1)).toEqual([
      ["PATCH /api/v2/integrations/i-1", { base_url: "http://moved.test", api_key: null }],
      ["PATCH /api/v2/printers/p-1", { name: "Big Voron" }],
    ]);
  });

  it("edits a PrusaLink username and password, and clears a username left empty", async () => {
    const { writes, dialog } = await openEdit({
      [CONNECTIONS]: () => json({ integrations: [PRUSA] }),
      "PATCH /api/v2/integrations/i-1": (body) => json({ ...PRUSA, ...(body as object) }),
    }, [printer("p-1", "Voron", { id: "i-1", kind: "prusalink" })]);
    expect(((await within(dialog).findByLabelText("Username")) as HTMLInputElement).value).toBe("maker");
    type("Username", "");
    type("New password", "new-password-canary");
    press("Save changes");
    expect(await screen.findByText("Saved Voron.")).toBeTruthy();
    expect(writes).toEqual([["PATCH /api/v2/integrations/i-1", { username: null, password: "new-password-canary" }]]);
  });

  it("says the connection was saved when the name write fails, and then sends only the name", async () => {
    let refuse = true;
    const { writes, dialog } = await openEdit({
      "PATCH /api/v2/integrations/i-1": patched,
      "PATCH /api/v2/printers/p-1": () => (refuse ? problem(503, "Service unavailable") : json({ ...CONFIG, id: "p-1", name: "Big Voron" })),
    });
    await within(dialog).findByLabelText("Address");
    type("Name", "Big Voron");
    type("New API key", "new-key-canary");
    press("Save changes");
    expect((await within(dialog).findByRole("alert")).textContent).toBe("The name was not saved: Service unavailable. Any change to the connection was saved.");
    refuse = false;
    press("Save changes");
    expect(await screen.findByText("Saved Big Voron.")).toBeTruthy();
    expect(writes.map(([key]) => key)).toEqual(["PATCH /api/v2/integrations/i-1", "PATCH /api/v2/printers/p-1", "PATCH /api/v2/printers/p-1"]);
  });

  it("works from the keyboard: the form submits, and Escape closes it and returns focus", async () => {
    const { writes, edit, dialog } = await openEdit({});
    await within(dialog).findByLabelText("Address");
    // Nothing changed, so submitting sends nothing.
    fireEvent.submit(within(dialog).getByLabelText("Name").closest("form") as HTMLFormElement);
    expect(await screen.findByText("Saved Voron.")).toBeTruthy();
    expect(writes).toEqual([]);
    edit.focus();
    fireEvent.click(edit);
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(document.activeElement).toBe(edit);
  });
});

describe("Deleting a printer", () => {
  it("asks first, then deletes the printer and its connection", async () => {
    let printers = [VORON];
    const writes = renderPrinters({
      [LIST]: () => json({ printers }),
      "DELETE /api/v2/printers/p-1": () => {
        printers = [];
        return json({ ...CONFIG, id: "p-1" });
      },
      "DELETE /api/v2/integrations/i-1": () => json({ ...VIEW, id: "i-1" }),
    });
    fireEvent.click(await screen.findByRole("button", { name: "Delete Voron" }));
    const dialog = screen.getByRole("dialog", { name: "Delete Voron?" });
    expect(within(dialog).getByText(/deletes the printer and its Moonraker connection/)).toBeTruthy();
    expect(writes).toEqual([]);
    press("Delete printer");
    expect(await screen.findByText("Deleted Voron.")).toBeTruthy();
    expect(writes.map(([key]) => key)).toEqual(["DELETE /api/v2/printers/p-1", "DELETE /api/v2/integrations/i-1"]);
    expect(await screen.findByText("No printers yet. Add one to see it on Farm.")).toBeTruthy();
  });

  it("leaves a connection another printer uses", async () => {
    const writes = renderPrinters({
      [LIST]: () => json({ printers: [VORON, printer("p-2", "Twin", VORON.integration)] }),
      "DELETE /api/v2/printers/p-1": () => json({ ...CONFIG, id: "p-1" }),
    });
    fireEvent.click(await screen.findByRole("button", { name: "Delete Voron" }));
    expect(screen.getByText("This deletes the printer. Its connection is used by another printer and stays.")).toBeTruthy();
    press("Delete printer");
    expect(await screen.findByText("Deleted Voron. Its connection is used by another printer and was kept.")).toBeTruthy();
    expect(writes.map(([key]) => key)).toEqual(["DELETE /api/v2/printers/p-1"]);
  });

  it("reads the list again before deleting a connection, and keeps one a printer added elsewhere uses", async () => {
    // The shown list has only Voron; another window has since added Twin on the same connection.
    let printers = [VORON];
    const writes = renderPrinters({
      [LIST]: () => json({ printers }),
      "DELETE /api/v2/printers/p-1": () => {
        printers = [printer("p-2", "Twin", VORON.integration)];
        return json({ ...CONFIG, id: "p-1" });
      },
    });
    fireEvent.click(await screen.findByRole("button", { name: "Delete Voron" }));
    press("Delete printer");
    expect(await screen.findByText("Deleted Voron. Its connection is used by another printer and was kept.")).toBeTruthy();
    expect(writes.map(([key]) => key)).toEqual(["DELETE /api/v2/printers/p-1"]);
  });

  it("keeps the connection when the list cannot be read to check it", async () => {
    let readable = true;
    const writes = renderPrinters({
      [LIST]: () => (readable ? json({ printers: [VORON] }) : problem(503, "Service unavailable")),
      "DELETE /api/v2/printers/p-1": () => {
        readable = false;
        return json({ ...CONFIG, id: "p-1" });
      },
    });
    fireEvent.click(await screen.findByRole("button", { name: "Delete Voron" }));
    press("Delete printer");
    expect(await screen.findByText(/^Deleted Voron\. Its connection was kept, because the printers could not be read/)).toBeTruthy();
    expect(writes.map(([key]) => key)).toEqual(["DELETE /api/v2/printers/p-1"]);
  });

  it("says the printer is gone when its connection could not be deleted, and offers only that write again", async () => {
    const writes = renderPrinters({
      [LIST]: () => json({ printers: [VORON] }),
      "DELETE /api/v2/printers/p-1": () => json({ ...CONFIG, id: "p-1" }),
      "DELETE /api/v2/integrations/i-1": () => problem(503, "Service unavailable"),
    });
    fireEvent.click(await screen.findByRole("button", { name: "Delete Voron" }));
    press("Delete printer");
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("The printer was deleted, but its connection was not: Service unavailable.");
    press("Delete connection");
    await waitFor(() => expect(writes).toHaveLength(3));
    expect(writes.map(([key]) => key)).toEqual([
      "DELETE /api/v2/printers/p-1",
      "DELETE /api/v2/integrations/i-1",
      "DELETE /api/v2/integrations/i-1",
    ]);
  });
});

describe("missing restored printer credentials (GRE-2168)", () => {
  const PRUSA_PRINTER = printer("p-prusa", "MK4", { id: "i-prusa", kind: "prusalink" });
  const MOON_RESTORED = printer("p-moon", "Voron Restored", { id: "i-moon", kind: "moonraker" });
  const MOON_SAVED = printer("p-saved", "RatRig", { id: "i-saved", kind: "moonraker" });

  it("shows missing-credential cues on restored printer rows and edit forms, and clears them when saved", async () => {
    let prusaPasswordSaved = false;
    const integrations = () => [
      { ...STORED, id: "i-prusa", kind: "prusalink", name: "MK4", username: "maker", has_api_key: false, has_password: prusaPasswordSaved },
      { ...STORED, id: "i-moon", kind: "moonraker", name: "Voron Restored", has_api_key: false, has_password: false },
      { ...STORED, id: "i-saved", kind: "moonraker", name: "RatRig", has_api_key: true, has_password: false },
    ];
    renderPrinters({
      [LIST]: () => json({ printers: [PRUSA_PRINTER, MOON_RESTORED, MOON_SAVED] }),
      [CONNECTIONS]: () => json({ integrations: integrations() }),
      "PATCH /api/v2/integrations/i-prusa": (body) => {
        if ((body as { password?: string }).password) prusaPasswordSaved = true;
        return json(integrations()[0]);
      },
    });

    const region = await section();
    await within(region).findByText("MK4");
    const printerRow = (name: string) => within(region).getByText(name, { selector: "dt" }).closest(".pp-fact") as HTMLElement;

    expect(printerRow("MK4").querySelector('[data-credential-status="missing"]')?.textContent).toBe(
      "Password not saved — edit to re-enter if restored from a backup.",
    );
    expect(printerRow("Voron Restored").querySelector('[data-credential-status="missing"]')?.textContent).toBe(
      "No API key saved — edit to re-enter if required after restore.",
    );
    expect(printerRow("RatRig").querySelector('[data-credential-status="missing"]')).toBeNull();

    fireEvent.click(within(region).getByRole("button", { name: "Edit Voron Restored" }));
    const moonDialog = screen.getByRole("dialog", { name: "Edit Voron Restored" });
    expect((await within(moonDialog).findByText(/No API key is set\. Enter one here/)).getAttribute("data-credential-status")).toBe("missing");
    press("Cancel");

    fireEvent.click(within(region).getByRole("button", { name: "Edit MK4" }));
    const prusaDialog = screen.getByRole("dialog", { name: "Edit MK4" });
    expect((await within(prusaDialog).findByText(/No password is set\. Enter the password here/)).getAttribute("data-credential-status")).toBe("missing");
    type("New password", "restored-prusa-pw-canary");
    press("Save changes");
    await screen.findByText("Saved MK4.");

    await waitFor(() => expect(printerRow("MK4").querySelector('[data-credential-status="missing"]')).toBeNull());
    expect(document.body.textContent).not.toContain("restored-prusa-pw-canary");
  });
});
