import { cleanup, render, screen, within } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { json } from "../core/response.test-utils";
import { routes } from "../routes";
import type { ManagedPlate } from "./managedPlates";
import { formatMm, PlatePreview } from "./PlatePreview";
import { health } from "./sendQueueFake.test-utils";

const PLATE_WITH_GEOMETRY: ManagedPlate = {
  plate_id: "plate_1",
  ordinal: 1,
  printer: {
    id: "p-1",
    name: "Micron",
    model: "Voron Micron",
    bed_width_um: 180000,
    bed_depth_um: 180000,
    bed_height_um: 180000,
    margin_um: 5000,
  },
  units: [
    {
      token: "ppu_1",
      object_name: "bracket-1",
      filename: "bracket.stl",
      x_um: 12000,
      y_um: 14500,
      width_um: 64000,
      depth_um: 48000,
      height_um: 18000,
      filament_hex: "#d97706",
      placement: "auto",
      pinned: true,
      completed: false,
    },
    {
      token: "ppu_2",
      object_name: "gear-1",
      filename: "gear.stl",
      x_um: 92000,
      y_um: 28000,
      width_um: 56000,
      depth_um: 56000,
      height_um: 12000,
      filament_hex: "#2563eb",
      placement: "auto",
      pinned: false,
      completed: true,
    },
  ],
};

function forceWebGlOff() {
  const getContext = vi
    .spyOn(HTMLCanvasElement.prototype, "getContext")
    .mockImplementation(() => null);
  vi.stubGlobal("WebGLRenderingContext", undefined);
  vi.stubGlobal("WebGL2RenderingContext", undefined);
  return getContext;
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("PlatePreview (GTK-02)", () => {
  it("formats micrometre measurements cleanly in millimetres", () => {
    expect(formatMm(180000)).toBe("180");
    expect(formatMm(14500)).toBe("14.5");
    expect(formatMm(5000)).toBe("5");
  });

  it("renders an SVG bed preview and text equivalent with WebGL forced off", () => {
    const getContext = forceWebGlOff();
    const { container } = render(<PlatePreview plate={PLATE_WITH_GEOMETRY} />);

    expect(container.querySelector("canvas")).toBeNull();
    expect(getContext).not.toHaveBeenCalled();

    const svg = screen.getByRole("img", { name: /Plate 1 bed preview/ });
    expect(svg.tagName.toLowerCase()).toBe("svg");
    expect(svg.getAttribute("viewBox")).toBe("0 0 180000 180000");

    const unitGroups = svg.querySelectorAll("[data-unit-token]");
    expect(unitGroups).toHaveLength(2);
    const firstRect = unitGroups[0]?.querySelector("rect");
    expect(firstRect?.getAttribute("x")).toBe("12000");
    expect(firstRect?.getAttribute("y")).toBe("14500");
    expect(firstRect?.getAttribute("width")).toBe("64000");
    expect(firstRect?.getAttribute("height")).toBe("48000");
    expect(firstRect?.getAttribute("data-pinned")).toBe("true");
    expect(unitGroups[0]?.querySelector("circle")?.getAttribute("fill")).toBe("#d97706");

    const describedById = svg.getAttribute("aria-describedby");
    expect(describedById).toBeTruthy();
    const textEquivalent = document.getElementById(describedById!);
    expect(textEquivalent?.textContent).toContain("bracket.stl");
    expect(textEquivalent?.textContent).toContain("64 × 48 × 18 mm");
    expect(textEquivalent?.textContent).toContain("at (12, 14.5) mm");
    expect(textEquivalent?.textContent).toContain("pinned");
    expect(textEquivalent?.textContent).toContain("gear.stl");
    expect(textEquivalent?.textContent).toContain("56 × 56 × 12 mm");
    expect(textEquivalent?.textContent).toContain("printed");
  });

  it("renders an empty bed SVG and empty text equivalent when no units are placed", () => {
    forceWebGlOff();
    render(
      <PlatePreview
        plate={{
          ...PLATE_WITH_GEOMETRY,
          ordinal: 2,
          units: [],
        }}
      />,
    );

    const svg = screen.getByRole("img", { name: /Plate 2 bed preview/ });
    expect(svg.querySelectorAll("[data-unit-token]")).toHaveLength(0);
    expect(screen.getByText("No units placed on Plate 2.")).toBeTruthy();
  });

  it("renders the text equivalent cleanly when bed dimensions are omitted", () => {
    forceWebGlOff();
    render(
      <PlatePreview
        plate={{
          plate_id: "plate_minimal",
          ordinal: 3,
          printer: { id: "p-3", name: "Trident", model: "Voron Trident" },
          units: [{ token: "ppu_9", filename: "mount.stl" }],
        }}
      />,
    );

    expect(screen.queryByRole("img")).toBeNull();
    expect(screen.getByText("mount.stl")).toBeTruthy();
  });

  it("renders the SVG plate preview on the Production tab with WebGL forced off", async () => {
    const getContext = forceWebGlOff();
    const fetchMock = vi.fn(async (path: string) => {
      if (path === "/health") return json(health("off"));
      if (path === "/api/v2/plans/2/plates") {
        return json({
          kind: "ready",
          plate_revision_id: 4,
          plate_revision_number: 2,
          plates: [PLATE_WITH_GEOMETRY],
          unplaced: [],
          unassigned: [],
        });
      }
      if (path === "/api/v2/slicer-instances") {
        return json({ default_instance_id: null, instances: [] });
      }
      return json(
        { type: "urn:print-partner:problem:not-found", title: "Not Found", status: 404 },
        404,
      );
    });
    vi.stubGlobal("fetch", fetchMock);

    const router = createMemoryRouter(routes, { initialEntries: ["/builds/2/production"] });
    const queryClient = createQueryClient();
    queryClient.setDefaultOptions({
      queries: { ...queryClient.getDefaultOptions().queries, retryDelay: 0 },
    });
    const { container } = render(<App router={router} queryClient={queryClient} />);

    const region = within(await screen.findByRole("region", { name: "Managed Plates" }));
    const svg = await region.findByRole("img", { name: /Plate 1 bed preview/ });
    expect(svg.getAttribute("viewBox")).toBe("0 0 180000 180000");
    const unitList = within(region.getByRole("list", { name: "Plate 1 units" }));
    expect(unitList.getByText("bracket.stl")).toBeTruthy();
    expect(unitList.getByText("gear.stl")).toBeTruthy();
    expect(container.querySelector("canvas")).toBeNull();
    expect(getContext).not.toHaveBeenCalled();
  });
});
