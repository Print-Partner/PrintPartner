import type { Proposal } from "@print-partner/rust-client";
import { onlineManager } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterEach, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { build, overviewOf } from "../core/overview.test-utils";
import { routes } from "../routes";

const proposal: Proposal = {
  id: "draft-review",
  plan_id: 2,
  label: "Apply reviewed Draft",
  summary: "Accept the reviewed Draft.",
  params: {},
  staged_by: "Evidence assistant",
  state: "pending",
  created_at: "2026-11-26T15:00:00Z",
  expires_at: "2026-11-26T23:00:00Z",
  depends_on: [],
};

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

it("shows the proposal source, expiry and dependencies, then reloads after applying", async () => {
  let actions: Proposal[] = [
    proposal,
    { ...proposal, id: "dependent", label: "Dependent proposal", depends_on: [proposal.id] },
    { ...proposal, id: "expired", label: "Expired proposal", state: "expired" },
  ];
  const fetchMock = vi.fn(async (path: string) => {
    const reply = (body: unknown) =>
      new Response(JSON.stringify(body), { headers: { "content-type": "application/json" } });
    if (path === "/api/v2/proposals") return reply({ actions, omitted: 0 });
    if (path === "/api/v2/proposals/draft-review/apply") {
      actions = actions.slice(1);
      return reply("applied");
    }
    return reply({});
  });
  vi.stubGlobal("fetch", fetchMock);
  render(
    <App
      router={createMemoryRouter(routes, { initialEntries: ["/apply"] })}
      queryClient={createQueryClient()}
    />,
  );
  const main = within(await screen.findByRole("main"));
  const expired = (await main.findByRole("heading", { name: "Expired proposal" })).closest("li")!;
  expect(within(expired).getByText("Expired")).toBeTruthy();
  expect(within(expired).getByRole<HTMLButtonElement>("button", { name: "Apply" }).disabled).toBe(
    true,
  );
  expect(main.getByText("Waiting for Apply reviewed Draft (Pending).")).toBeTruthy();
  const buttons = main.getAllByRole<HTMLButtonElement>("button", { name: "Apply" });
  expect(buttons[1].disabled).toBe(true);
  await waitFor(() => expect(buttons[0].disabled).toBe(false));
  expect(main.getAllByText("Evidence assistant")).toHaveLength(3);
  fireEvent.click(buttons[0]);
  expect(await main.findByText("Applied: Apply reviewed Draft")).toBeTruthy();
  expect(main.queryByRole("heading", { name: proposal.label })).toBeNull();
  expect(main.getAllByRole<HTMLButtonElement>("button", { name: "Apply" })[0].disabled).toBe(false);
});

it("refuses Apply without a network, with the reason, and sends nothing on reconnect", async () => {
  const fetchMock = vi.fn(async (path: string) =>
    Response.json(
      path === "/api/v2/proposals"
        ? { actions: [proposal], omitted: 0 }
        : path.endsWith("/apply")
          ? "applied"
          : {},
    ),
  );
  vi.stubGlobal("fetch", fetchMock);
  const applied = () => fetchMock.mock.calls.filter(([path]) => path.endsWith("/apply")).length;
  try {
    onlineManager.setOnline(false);
    render(
      <App
        router={createMemoryRouter(routes, { initialEntries: ["/apply"] })}
        queryClient={createQueryClient()}
      />,
    );
    const main = within(await screen.findByRole("main"));
    const apply = await main.findByRole<HTMLButtonElement>("button", { name: "Apply" });
    const dismiss = main.getByRole<HTMLButtonElement>("button", { name: "Dismiss" });
    // Dismiss turns on with the core's first answer, so Apply is off for the network alone.
    await waitFor(() => expect(dismiss.disabled).toBe(false));
    expect(apply.disabled).toBe(false);
    expect(apply.getAttribute("aria-disabled")).toBe("true");
    expect(document.getElementById(apply.getAttribute("aria-describedby")!)?.textContent).toBe(
      "Apply is off: this device has no network, and Plan edits wait until it is back.",
    );
    fireEvent.click(apply);
    act(() => onlineManager.setOnline(true));
    await waitFor(() => expect(apply.hasAttribute("aria-disabled")).toBe(false));
    expect(applied()).toBe(0);
    fireEvent.click(apply);
    expect(await main.findByText("Applied: Apply reviewed Draft")).toBeTruthy();
    expect(applied()).toBe(1);
  } finally {
    onlineManager.setOnline(true);
  }
});

it("shows the Build's new next action when its first read started before the Apply landed", async () => {
  let land: (() => void) | undefined;
  const overview = overviewOf(async (path) => {
    if (path === "/api/v2/proposals") return Response.json({ actions: [proposal], omitted: 0 });
    if (!path.endsWith("/apply")) return Response.json({});
    return new Promise((done) => (land = () => done(Response.json("applied"))));
  });
  vi.stubGlobal("fetch", overview.fetchMock);
  const router = createMemoryRouter(routes, { initialEntries: ["/apply"] });
  render(<App router={router} queryClient={createQueryClient()} />);
  const apply = await screen.findByRole<HTMLButtonElement>("button", { name: "Apply" });
  await waitFor(() => expect(apply.disabled).toBe(false));
  fireEvent.click(apply);
  await waitFor(() => expect(land).toBeTruthy());
  await act(() => router.navigate("/builds/2"));
  await waitFor(() => expect(overview.asked()).toBe(true));
  overview.write();
  await act(async () => land!());
  await act(() => new Promise((done) => setTimeout(done, 50)));
  overview.answerOld();
  expect(await screen.findByText("New step")).toBeTruthy();
  expect(screen.queryByText("Old step")).toBeNull();
});

const json = (body: unknown) => Response.json(body);

it("shows the Build that an Apply creates when the first read of Builds started before it landed", async () => {
  let land: (() => void) | undefined;
  let created = false;
  const old: (() => void)[] = [];
  const list = () => json({ profiles: created ? [build] : [] });
  vi.stubGlobal(
    "fetch",
    vi.fn(async (path: string) => {
      if (path === "/api/v2/proposals")
        return json({ actions: [{ ...proposal, plan_id: 0 }], omitted: 0 });
      if (path.endsWith("/apply"))
        return new Promise((done) => (land = () => done(json("applied"))));
      if (path !== "/api/v2/plans") return json({});
      const answer = list();
      return created ? answer : new Promise((done) => old.push(() => done(answer)));
    }),
  );
  const router = createMemoryRouter(routes, { initialEntries: ["/apply"] });
  render(<App router={router} queryClient={createQueryClient()} />);
  const apply = await screen.findByRole<HTMLButtonElement>("button", { name: "Apply" });
  await waitFor(() => expect(apply.disabled).toBe(false));
  fireEvent.click(apply);
  await waitFor(() => expect(land).toBeTruthy());
  await act(() => router.navigate("/builds"));
  await waitFor(() => expect(old).toHaveLength(1));
  created = true;
  await act(async () => land!());
  await act(() => new Promise((done) => setTimeout(done, 50)));
  old[0]!();
  expect(await screen.findByText("Bracket kit")).toBeTruthy();
});
