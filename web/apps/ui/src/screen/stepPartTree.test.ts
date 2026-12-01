import { describe, expect, it } from "vitest";
import { filterPartTree, isStepPath, nestParts } from "./StepPartTree";

const part = (name: string, depth: number, productId = name, instance: string | null = null) => ({
  name,
  product_id: productId,
  instance,
  depth,
});

describe("STEP part tree helpers", () => {
  it("nests a depth-first list by depth", () => {
    const nested = nestParts([
      part("A", 0),
      part("B", 1),
      part("C", 2),
      part("D", 3),
      part("E", 1),
      part("F", 0),
    ]);
    const names = (nodes: ReturnType<typeof nestParts>): unknown[] =>
      nodes.map((node) => [node.part.name, names(node.children)]);
    expect(names(nested)).toEqual([
      ["A", [["B", [["C", [["D", []]]]]], ["E", []]]],
      ["F", []],
    ]);
  });

  it("keeps a part whose parent is missing at the top level", () => {
    expect(nestParts([part("Orphan", 2)]).map((node) => node.part.name)).toEqual(["Orphan"]);
  });

  it("knows a STEP path by its extension in any case", () => {
    expect(["a.step", "b/c.STP", "d.Step"].every(isStepPath)).toBe(true);
    expect(["a.stl", "step", "a.step.txt"].some(isStepPath)).toBe(false);
  });

  it("filters nested part trees while preserving ancestors and matching metadata", () => {
    const nested = nestParts([
      part("Printer", 0, "PRN-1"),
      part("Frame", 1, "FRM-1", "Frame:1"),
      part("Carriage", 2, "CAR-1", "Carriage:1"),
      part("Hotend", 3, "HOT-1", "Hotend:1"),
      part("", 2, "SCR-M3", "Screw:1"),
      part("Bed", 1, "BED-1", "Bed:1"),
    ]);

    expect(filterPartTree(nested, "   ")).toEqual({
      nodes: nested,
      matchedCount: 6,
    });

    const hotend = filterPartTree(nested, "HOT-1");
    expect(hotend.matchedCount).toBe(1);
    const outline = (nodes: ReturnType<typeof nestParts>): unknown[] =>
      nodes.map((node) => [node.part.name || node.part.product_id, outline(node.children)]);
    expect(outline(hotend.nodes)).toEqual([
      ["Printer", [["Frame", [["Carriage", [["Hotend", []]]]]]]],
    ]);

    const screw = filterPartTree(nested, "screw:1");
    expect(screw.matchedCount).toBe(1);
    expect(outline(screw.nodes)).toEqual([["Printer", [["Frame", [["SCR-M3", []]]]]]]);

    expect(filterPartTree(nested, "missing-part")).toEqual({ nodes: [], matchedCount: 0 });
  });
});
