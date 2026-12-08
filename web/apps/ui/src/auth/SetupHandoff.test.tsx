import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { use } from "react";
import { createMemoryRouter } from "react-router";
import { afterEach, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { routes } from "../routes";

// Today stays unrendered until `todayReady` resolves, so the route change to Today is
// still an uncommitted transition, as on a slow desktop web view.
let releaseToday = () => {};
let todayReady = Promise.resolve();
vi.mock("../today/TodayScreen", () => ({
  TodayScreen: () => {
    use(todayReady);
    return <h1>Today</h1>;
  },
}));

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

it("opens Today, not sign-in, when the status read after setup finds the new owner (GRE-2189)", async () => {
  todayReady = new Promise<void>((resolve) => (releaseToday = resolve));
  let registered = false;
  const statusReads: boolean[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn((path: string) =>
      Promise.resolve().then(() => {
        const route = path.split("?")[0];
        if (route === "/auth/status") {
          statusReads.push(registered);
          return json({ setup_required: !registered });
        }
        if (route === "/auth/register") {
          registered = true;
          return json({
            user: {
              user_id: "user-1",
              login: "owner",
              display_name: "Owner",
              email: "owner@example.com",
              provider: "email",
              is_admin: true,
              hasPassword: true,
            },
          });
        }
        // The new owner's session is valid: no read answers 401.
        return json({ detail: "not in this test" }, registered ? 503 : 401);
      }),
    ),
  );
  const router = createMemoryRouter(routes, { initialEntries: ["/setup"] });
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({
    queries: { ...queryClient.getDefaultOptions().queries, retry: false },
  });
  const visited: string[] = [];
  const stop = router.subscribe((state) => visited.push(state.location.pathname));
  try {
    render(<App router={router} queryClient={queryClient} />);
    for (const [label, value] of [
      ["Email", "owner@example.com"],
      ["Password", "password-1234"],
      ["Password again", "password-1234"],
    ]) {
      fireEvent.change(await screen.findByLabelText(label), { target: { value } });
    }
    fireEvent.click(screen.getByRole("button", { name: "Create account" }));
    // The setup screen is still showing and reads the status again; the core now has an owner.
    await waitFor(() => expect(statusReads).toContain(true));
    await act(() => new Promise((resolve) => setTimeout(resolve, 20)));
    expect(visited).not.toContain("/login");
    await act(async () => releaseToday());
    expect(await screen.findByRole("heading", { name: "Today" })).toBeTruthy();
    expect(router.state.location.pathname).toBe("/today");
    expect(visited).not.toContain("/login");
  } finally {
    stop();
  }
});
