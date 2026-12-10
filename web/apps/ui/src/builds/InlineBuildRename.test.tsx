import type { ProfileList, ProfileSummary } from "@print-partner/rust-client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import axe from "axe-core";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { buildsQuery } from "../core/builds";
import type { BuildData } from "./BuildWorkspace";
import { InlineBuildRename } from "./InlineBuildRename";

const summary = (id: number, name: string): ProfileSummary => ({
  id,
  name,
  order_number: null,
  special_request: null,
  part_count: 4,
  accepted_progress: { kind: "empty" },
  build_stale: false,
  freshness: { status: "current", accepted_input_set_id: 1, accepted_at: "2026-10-02T00:05:00Z" },
  archived_at: null,
  last_used_at: null,
  customer: null,
  due_date: null,
});

const json = (body: unknown, status = 200, type = "application/json") =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": type } });

const taken = (name: string) =>
  json(
    {
      type: "urn:print-partner:problem:conflict",
      title: "Conflict",
      status: 409,
      code: "duplicate_build_name",
      name,
    },
    409,
    "application/problem+json",
  );

let client: QueryClient;
let sent: { method: string; path: string; body: unknown }[];
let answer: (name: string) => Response;

beforeEach(() => {
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  client.setQueryData<ProfileList>(buildsQuery.queryKey, {
    profiles: [summary(7, "Dragon"), summary(8, "Taken")],
  });
  client.setQueryData<BuildData>(["core", "build", 7], { build: summary(7, "Dragon"), layers: [] });
  sent = [];
  answer = (name) => json(summary(7, name));
  vi.stubGlobal(
    "fetch",
    vi.fn(async (path: string, init?: RequestInit) => {
      const body: unknown = init?.body ? JSON.parse(String(init.body)) : undefined;
      sent.push({ method: init?.method ?? "GET", path, body });
      if (init?.method === "PATCH") return answer((body as { name: string }).name);
      return json({}, 404);
    }),
  );
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

/** The rename control for the cached Build 7, as the header and list render it. */
function Rename() {
  const build = client.getQueryData<BuildData>(["core", "build", 7])!.build;
  return (
    <main>
      <h1>Build</h1>
      <InlineBuildRename build={build}>
        <span>{build.name}</span>
      </InlineBuildRename>
    </main>
  );
}

function setup() {
  const view = render(
    <QueryClientProvider client={client}>
      <Rename />
    </QueryClientProvider>,
  );
  fireEvent.click(screen.getByRole("button", { name: "Rename Dragon" }));
  const input = screen.getByRole<HTMLInputElement>("textbox", { name: "Build name" });
  return {
    input,
    rerender: () =>
      view.rerender(
        <QueryClientProvider client={client}>
          <Rename />
        </QueryClientProvider>,
      ),
  };
}

const patches = () => sent.filter((request) => request.method === "PATCH");

async function noAxeViolations() {
  const results = await axe.run(document.body, {
    runOnly: {
      type: "tag",
      values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"],
    },
    rules: { "color-contrast": { enabled: false } },
  });
  expect(results.violations).toEqual([]);
}

describe("InlineBuildRename", () => {
  it("edits the name in place, previews old → new, saves on Enter and undoes in one step", async () => {
    const { input, rerender } = setup();
    expect(input).toHaveProperty("value", "Dragon");
    expect(document.activeElement).toBe(input);
    expect(input.selectionStart).toBe(0);
    expect(input.selectionEnd).toBe(6);

    fireEvent.change(input, { target: { value: "  Red Dragon  " } });
    const reason = document.getElementById(input.getAttribute("aria-describedby")!)!;
    expect(reason.textContent).toBe("Dragon → to Red Dragon. Enter saves, Escape cancels.");
    expect(input.getAttribute("aria-invalid")).toBe("false");
    await noAxeViolations();

    fireEvent.submit(input.closest("form")!);
    await screen.findByText(/^Renamed/);
    expect(patches()).toEqual([
      { method: "PATCH", path: "/api/v2/plans/7", body: { name: "Red Dragon" } },
    ]);
    // The Build's own read and the Builds list show the new name at once.
    expect(client.getQueryData<BuildData>(["core", "build", 7])?.build.name).toBe("Red Dragon");
    expect(
      client.getQueryData<ProfileList>(buildsQuery.queryKey)?.profiles.map((build) => build.name),
    ).toEqual(["Red Dragon", "Taken"]);
    rerender();
    expect(screen.getByRole("button", { name: "Rename Red Dragon" })).toBe(document.activeElement);
    expect(screen.getByRole("status").textContent).toBe(
      "Renamed Dragon → to Red Dragon. Undo rename",
    );
    await noAxeViolations();

    fireEvent.click(screen.getByRole("button", { name: "Undo rename" }));
    await screen.findByText("Name restored to Dragon.");
    expect(patches().at(-1)?.body).toEqual({ name: "Dragon" });
    expect(client.getQueryData<BuildData>(["core", "build", 7])?.build.name).toBe("Dragon");
  });

  it("cancels on Escape without saving and returns focus to Rename", () => {
    const { input } = setup();
    fireEvent.change(input, { target: { value: "Something else" } });
    fireEvent.keyDown(input, { key: "Escape" });
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.getByText("Dragon")).toBeTruthy();
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Rename Dragon" }));
    expect(sent).toEqual([]);
  });

  it("saves when the field loses focus", async () => {
    const { input } = setup();
    fireEvent.change(input, { target: { value: "Wyvern" } });
    fireEvent.blur(input);
    await screen.findByText(/^Renamed/);
    expect(patches().map((request) => request.body)).toEqual([{ name: "Wyvern" }]);
  });

  it("closes without a write when the trimmed name is unchanged", () => {
    const { input } = setup();
    fireEvent.change(input, { target: { value: "  Dragon " } });
    fireEvent.submit(input.closest("form")!);
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(sent).toEqual([]);
  });

  it.each([
    ["   ", "Enter a Build name. A name of only spaces is not a name."],
    [" Taken ", "Another Build is already named “Taken”. Choose a different name."],
  ])("refuses %j inline before sending", async (typed, text) => {
    const { input } = setup();
    fireEvent.change(input, { target: { value: typed } });
    expect(input.getAttribute("aria-invalid")).toBe("true");
    expect(document.getElementById(input.getAttribute("aria-describedby")!)!.textContent).toBe(
      text,
    );
    fireEvent.submit(input.closest("form")!);
    fireEvent.blur(input);
    expect(screen.getByRole("textbox", { name: "Build name" })).toBe(input);
    expect(sent).toEqual([]);
    await noAxeViolations();
  });

  it("shows the core's duplicate-name refusal inline and keeps editing", async () => {
    answer = () => taken("Elsewhere");
    const { input } = setup();
    fireEvent.change(input, { target: { value: "Elsewhere" } });
    await act(async () => {
      fireEvent.submit(input.closest("form")!);
    });
    await waitFor(() => expect(input.getAttribute("aria-invalid")).toBe("true"));
    expect(document.getElementById(input.getAttribute("aria-describedby")!)!.textContent).toBe(
      "Another Build is already named “Elsewhere”. Choose a different name.",
    );
    expect(client.getQueryData<BuildData>(["core", "build", 7])?.build.name).toBe("Dragon");
    fireEvent.change(input, { target: { value: "Elsewhere 2" } });
    expect(input.getAttribute("aria-invalid")).toBe("false");
  });
});
