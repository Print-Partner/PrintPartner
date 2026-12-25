import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { json } from "../core/response.test-utils";
import { routes } from "../routes";
import type { SetupPlateWorkspace, SetupUnit } from "./managedPlates";
import { changeText, partsToPrint, unitNumbers } from "./plateUnits";
import { health } from "./sendQueueFake.test-utils";

const BASIS = {
  profile_id: 2,
  plan_version: 5,
  plan_revision_id: 9,
  plan_revision_digest: "a".repeat(64),
  required_unit_mapping_digest: "b".repeat(64),
};
const BED = {
  bed_width_um: 180_000,
  bed_depth_um: 180_000,
  bed_height_um: 180_000,
  margin_um: 5_000,
};
const VORON = { id: "voron", name: "Voron", model: "Voron 2.4", ...BED };
const MICRON = { id: "micron", name: "Micron", model: "Micron", ...BED };

const unit = (part: number, number: number, completed = false): SetupUnit => ({
  token: `ppu_${part}_${number}`,
  part_id: part,
  filename: part === 1 ? "bracket.stl" : `part_${part}.stl`,
  source_directory: "frame",
  source_layer: "base",
  role: "main",
  completed,
});

/** The ticket's example: five brackets called for, the first three printed. */
const FIVE = [1, 2, 3, 4, 5].map((n) => unit(1, n, n <= 3));

const setupWorkspace = (over: Partial<SetupPlateWorkspace> = {}): SetupPlateWorkspace => ({
  kind: "setup",
  basis: BASIS,
  expected_plate_revision_id: 4,
  printers: [MICRON, VORON],
  units: FIVE,
  ...over,
});

const READY = {
  kind: "ready",
  plate_revision_id: 5,
  plate_revision_number: 5,
  plates: [
    {
      plate_id: "plate_1",
      ordinal: 1,
      printer: VORON,
      units: [
        { token: "ppu_1_4", completed: false },
        { token: "ppu_1_5", completed: false },
      ],
    },
  ],
  unplaced: [],
  unassigned: FIVE.slice(0, 3),
};

const problem = (status: number, members: object) =>
  json({ type: "about:blank", title: "Refused", status, ...members }, status);

type Answer = Response | Promise<Response>;

function open(plates: () => Answer, initialize: () => Answer = () => json(READY)) {
  const writes: { path: string; body: unknown }[] = [];
  const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
    if (init?.method && init.method !== "GET") {
      writes.push({ path, body: JSON.parse(String(init.body)) });
      return initialize();
    }
    if (path === "/health") return json(health("off"));
    if (path === "/api/v2/plans/2/plates") return plates();
    if (path === "/api/v2/slicer-instances")
      return json({ default_instance_id: null, instances: [] });
    return json({ type: "about:blank", title: "Not Found", status: 404 }, 404);
  });
  vi.stubGlobal("fetch", fetchMock);
  const router = createMemoryRouter(routes, { initialEntries: ["/builds/2/production"] });
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({
    ...queryClient.getDefaultOptions(),
    queries: { ...queryClient.getDefaultOptions().queries, retryDelay: 0 },
  });
  render(<App router={router} queryClient={queryClient} />);
  return { writes, queryClient };
}

const press = (name: string) =>
  fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name }));
const pick = (label: string, value: string) =>
  fireEvent.change(screen.getByLabelText(label), { target: { value } });
const openForm = async () => {
  fireEvent.click(await screen.findByRole("button", { name: "Prepare Plates" }));
  return screen.findByRole("dialog", { name: "Prepare Plates" });
};
const region = () => screen.getByRole("region", { name: "Managed Plates", hidden: true });

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("Prepare Plates", () => {
  it("lays out only the units left to print, after a review, with the Plan it showed", async () => {
    let made = false;
    const { writes } = open(
      () => json(made ? READY : setupWorkspace()),
      () => ((made = true), json(READY)),
    );
    const dialog = await openForm();
    expect(dialog.textContent).toContain(
      "2 units left to print. Already printed, and not laid out again: 3 of 5.",
    );
    expect(dialog.textContent).toContain("units 4 and 5 of 5");
    press("Review");
    expect(dialog.textContent).toContain("Choose a printer for at least one unit.");

    pick("Printer for all 2 units", "voron");
    press("Review");
    expect(dialog.textContent).toContain("Voron (Voron 2.4): 2 units");
    expect(dialog.textContent).toContain("bracket.stl units 4 and 5 of 5");
    expect(writes).toEqual([]);

    press("Prepare Plates");
    const notice = await screen.findByText(
      "Prepared 1 Plate for 2 units. Nothing was sent to a printer.",
    );
    expect(writes).toEqual([
      {
        path: "/api/v2/plans/2/plates/initialize",
        body: {
          expected: BASIS,
          expected_plate_revision_id: 4,
          assignments: [
            { token: "ppu_1_4", printer_id: "voron" },
            { token: "ppu_1_5", printer_id: "voron" },
          ],
        },
      },
    ]);
    expect(screen.queryByRole("dialog")).toBeNull();
    await waitFor(() => expect(document.activeElement).toBe(notice.parentElement));
    expect(region().textContent).toContain(
      "The managed 3MF holds every unit on these Plates: 2 units. Remaining units only changes the STL pack, not this file.",
    );
    expect(region().textContent).toContain(
      "3 units of the accepted Plan are not on a Plate: 3 printed and 0 left to print.",
    );
  });

  it("chooses a printer for one unit, and names the ones left off", async () => {
    const { writes } = open(() => json(setupWorkspace()));
    const dialog = await openForm();
    press("Choose for each unit of bracket.stl");
    pick("Printer for bracket.stl unit 5", "micron");
    expect(screen.getByLabelText<HTMLSelectElement>("Printer for all 2 units").value).toBe("mixed");
    press("Review");
    expect(dialog.textContent).toContain(
      "Micron: 1 unitbracket.stl unit 5 of 5base · frame · main",
    );
    expect(dialog.textContent).toContain("Not on a Plate: 1 unitbracket.stl unit 4 of 5");
    press("Prepare Plates");
    await waitFor(() => expect(writes).toHaveLength(1));
    expect(writes[0]?.body).toMatchObject({
      assignments: [{ token: "ppu_1_5", printer_id: "micron" }],
    });
  });

  it("Back keeps the choice, and Cancel writes nothing", async () => {
    const { writes } = open(() => json(setupWorkspace()));
    await openForm();
    pick("Printer for all 2 units", "micron");
    press("Review");
    press("Back");
    expect(screen.getByLabelText<HTMLSelectElement>("Printer for all 2 units").value).toBe(
      "micron",
    );
    press("Cancel");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(writes).toEqual([]);
  });

  it("tells printers with one name and model apart, in the lists and in the review", async () => {
    const printers = [
      VORON,
      { ...VORON, id: "tall", bed_height_um: 250_500 },
      { ...VORON, id: "twin" },
      MICRON,
    ];
    open(() => json(setupWorkspace({ printers })));
    await openForm();
    const list = screen.getByLabelText<HTMLSelectElement>("Printer for all 2 units");
    expect([...list.options].map(({ text }) => text)).toEqual([
      "Not on a Plate",
      "Voron (Voron 2.4), 180 × 180 × 180 mm bed, ID voron",
      "Voron (Voron 2.4), 180 × 180 × 250.5 mm bed",
      "Voron (Voron 2.4), 180 × 180 × 180 mm bed, ID twin",
      "Micron",
    ]);
    pick("Printer for all 2 units", "tall");
    press("Review");
    expect(
      screen.getByRole("heading", {
        name: "Voron (Voron 2.4), 180 × 180 × 250.5 mm bed: 2 units",
      }),
    ).toBeTruthy();
  });

  it("chooses the only printer, and a filter limits what one choice covers", async () => {
    const units = Array.from({ length: 60 }, (_, i) => unit(i + 10, 1));
    const { writes } = open(() => json(setupWorkspace({ units, printers: [VORON] })));
    const dialog = await openForm();
    expect(screen.getByLabelText<HTMLSelectElement>("Printer for all 60 units").value).toBe(
      "voron",
    );
    expect(within(dialog).getAllByRole("listitem")).toHaveLength(50);
    press("Show 10 more of 60 Parts");
    expect(within(dialog).getAllByRole("listitem")).toHaveLength(60);
    fireEvent.change(screen.getByLabelText("Filter by Part, Source folder or role"), {
      target: { value: "part_1" },
    });
    pick("Printer for the 10 units that match", "");
    press("Review");
    press("Prepare Plates");
    await waitFor(() => expect(writes).toHaveLength(1));
    // "part_1" matches part_10.stl to part_19.stl.
    expect(writes[0]?.body).toHaveProperty(
      "assignments",
      units.slice(10).map(({ token }) => ({ token, printer_id: "voron" })),
    );
  });

  it("shows what changed when the core refuses an old Plan, and sends nothing again", async () => {
    let plan = setupWorkspace();
    const { writes } = open(
      () => json(plan),
      () => {
        plan = setupWorkspace({
          basis: { ...BASIS, plan_revision_id: 10 },
          units: [...FIVE, unit(1, 6)],
        });
        return problem(409, { code: "accepted_plan_changed", detail: "Accepted Plan changed" });
      },
    );
    const dialog = await openForm();
    pick("Printer for all 2 units", "voron");
    press("Review");
    press("Prepare Plates");
    await waitFor(() =>
      expect(dialog.textContent).toContain(
        "No Plates were prepared, because the accepted Plan or its Plates had changed.",
      ),
    );
    expect(dialog.textContent).toContain(
      "The accepted Plan changed while you were choosing. 1 unit to print was added. Check the printers below before you go on.",
    );
    expect(dialog.textContent).toContain("units 4 to 6 of 6");
    expect(screen.getByLabelText<HTMLSelectElement>("Printer for all 3 units").value).toBe("mixed");
    expect(writes).toHaveLength(1);

    pick("Printer for all 3 units", "voron");
    press("Review");
    press("Prepare Plates");
    await waitFor(() => expect(writes).toHaveLength(2));
    expect(writes[1]?.body).toMatchObject({ expected: { plan_revision_id: 10 } });
  });

  it.each([
    [
      "a unit was printed",
      { units: FIVE.map((u, i) => ({ ...u, completed: i < 4 })) },
      "1 unit is no longer to print.",
    ],
    [
      "a printer was renamed",
      { printers: [MICRON, { ...VORON, name: "Garage" }] },
      "A printer, or its bed size, changed.",
    ],
    [
      "a bed got another size",
      { printers: [MICRON, { ...VORON, bed_depth_um: 90_000 }] },
      "A printer, or its bed size, changed.",
    ],
  ])("sends nothing when %s after the review", async (_, change, text) => {
    let now = setupWorkspace();
    const { writes } = open(() => json(now));
    const dialog = await openForm();
    pick("Printer for all 2 units", "voron");
    press("Review");
    now = setupWorkspace(change);
    press("Prepare Plates");
    await waitFor(() =>
      expect(dialog.textContent).toContain(
        `Something changed while you were choosing. ${text} Check the printers below before you go on.`,
      ),
    );
    expect(dialog.textContent).toContain(
      "No Plates were prepared, because something had changed since this choice was shown.",
    );
    expect(writes).toEqual([]);
    press("Review");
    press("Prepare Plates");
    await waitFor(() => expect(writes).toHaveLength(1));
  });

  it("sends nothing when the Plates cannot be read again after the review", async () => {
    let isDown = false;
    const { writes } = open(() => (isDown ? json({}, 503) : json(setupWorkspace())));
    const dialog = await openForm();
    pick("Printer for all 2 units", "voron");
    press("Review");
    isDown = true;
    press("Prepare Plates");
    await waitFor(() => expect(dialog.textContent).toContain("Nothing was sent to the core."));
    expect(writes).toEqual([]);
  });

  it("tells two Parts with one file name apart in the review", async () => {
    const units = ["left", "right"].map((folder, i) => ({
      ...unit(i + 1, 1),
      filename: "bracket.stl",
      source_directory: folder,
    }));
    open(() => json(setupWorkspace({ units })));
    const dialog = await openForm();
    const [left] = screen.getAllByLabelText("Printer for bracket.stl unit 1");
    fireEvent.change(left!, { target: { value: "voron" } });
    press("Review");
    expect(dialog.textContent).toContain(
      "Voron (Voron 2.4): 1 unitbracket.stl unit 1 of 1base · left · main",
    );
    expect(dialog.textContent).toContain(
      "Not on a Plate: 1 unitbracket.stl unit 1 of 1base · right · main",
    );
  });

  it("names the unit that does not fit and keeps the choice", async () => {
    open(
      () => json(setupWorkspace()),
      () =>
        problem(422, {
          code: "unit_too_large",
          detail: "Required unit does not fit the selected Printer",
          token: "ppu_1_5",
          printer_id: "micron",
        }),
    );
    const dialog = await openForm();
    pick("Printer for all 2 units", "micron");
    press("Review");
    press("Prepare Plates");
    await waitFor(() =>
      expect(dialog.textContent).toContain(
        "No Plates were prepared. bracket.stl unit 5 does not fit Micron. Choose another printer for it, or leave it off.",
      ),
    );
    expect(screen.getByLabelText<HTMLSelectElement>("Printer for all 2 units").value).toBe(
      "micron",
    );
    pick("Printer for all 2 units", "voron");
    await waitFor(() => expect(dialog.textContent).not.toContain("does not fit"));
  });

  it("reads the Plates again after a lost answer, and shows the ones the core made", async () => {
    let made = false;
    const { writes } = open(
      () => json(made ? READY : setupWorkspace()),
      () => {
        made = true;
        throw new TypeError("Failed to fetch");
      },
    );
    await openForm();
    pick("Printer for all 2 units", "voron");
    press("Review");
    press("Prepare Plates");
    await screen.findByText(/The answer to Prepare Plates was lost/);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(writes).toHaveLength(1);
  });

  it("keeps the result of a write whose form was closed", async () => {
    let answer: (response: Response) => void = () => {};
    open(
      () => json(setupWorkspace()),
      () => new Promise<Response>((resolve) => (answer = resolve)),
    );
    const dialog = await openForm();
    pick("Printer for all 2 units", "voron");
    press("Review");
    press("Prepare Plates");
    await within(dialog).findByText("Preparing Plates.");
    press("Close");
    expect(region().textContent).toContain("Preparing Plates.");
    answer(problem(500, { detail: "Accepted Plate data is inconsistent" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toBe(
      "Print Partner could not confirm whether the Plates were prepared, and the core has none for this Plan now. You can try again: it does not make them twice.",
    );
  });

  it("says why there is nothing to prepare", async () => {
    open(() => json(setupWorkspace({ printers: [] })));
    await screen.findByText(/No printer has a bed width, depth and height yet/);
    expect(screen.queryByRole("button", { name: "Prepare Plates" })).toBeNull();
    const link = within(region()).getByRole("link", { name: "See Printers in Settings" });
    expect(link.getAttribute("href")).toBe("/settings#printers");
    cleanup();
    open(() => json(setupWorkspace({ units: FIVE.slice(0, 3) })));
    await screen.findByText(
      "Every unit of the accepted Plan is printed, so there is nothing to lay out.",
    );
  });
});

describe("plate units", () => {
  it("numbers units by their place in the Part, printed ones included", () => {
    expect(
      partsToPrint([unit(1, 1, true), unit(1, 2), unit(3, 1, true), unit(1, 3)]).map((part) => [
        part.filename,
        part.required,
        part.units.map(({ number }) => number),
      ]),
    ).toEqual([["bracket.stl", 3, [2, 3]]]);
  });

  it("joins runs of unit numbers", () => {
    expect([[4], [4, 5], [1, 2, 3, 5], [1, 3, 5]].map(unitNumbers)).toEqual([
      "unit 4",
      "units 4 and 5",
      "units 1 to 3 and 5",
      "units 1, 3 and 5",
    ]);
  });

  it("says when a unit was printed meanwhile and the Plan is the same", () => {
    const after = setupWorkspace({ units: FIVE.map((u, i) => ({ ...u, completed: i < 4 })) });
    expect(changeText(setupWorkspace(), after)).toBe(
      "Something changed while you were choosing. 1 unit is no longer to print. Check the printers below before you go on.",
    );
  });
});
