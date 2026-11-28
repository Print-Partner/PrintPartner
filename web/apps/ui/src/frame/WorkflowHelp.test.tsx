import type { Health } from "@print-partner/rust-client";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { routes } from "../routes";
import { CHECKOFF_KEY_SUMMARY, PLAN_HELP, WORKFLOW_TOPICS, type WorkflowTopicId } from "./workflowHelp";

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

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
  modules: [
    { module: "farm", state: "on" },
    { module: "orders", state: "on" },
  ],
};

function renderRoute(path: string, extra: Record<string, unknown> = {}) {
  const requests = vi.fn((rawPath: string, _init?: RequestInit) => {
    const pathname = rawPath.split("?")[0]!;
    if (pathname in extra) return Promise.resolve(json(extra[pathname]));
    if (pathname === "/health") return Promise.resolve(json(HEALTH));
    if (pathname === "/auth/status") {
      return Promise.resolve(json({ setup_required: false, recovery_email_available: false }));
    }
    return Promise.resolve(json({}));
  });
  vi.stubGlobal("fetch", requests);
  const router = createMemoryRouter(routes, { initialEntries: [path] });
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({
    queries: { ...queryClient.getDefaultOptions().queries, retry: false },
  });
  render(<App router={router} queryClient={queryClient} />);
  return { requests };
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const POINT_OF_USE_CASES: readonly {
  label: string;
  path: string;
  topic: WorkflowTopicId;
  trigger: string;
  heading: string;
  expectedText: string;
  extra?: Record<string, unknown>;
}[] = [
  {
    label: "Sign-in",
    path: "/login",
    topic: "sign-in",
    trigger: "Sign-in help",
    heading: "Sign-in and setup",
    expectedText: "Setup creates the single owner account",
  },
  {
    label: "Setup",
    path: "/setup",
    topic: "sign-in",
    trigger: "Sign-in help",
    heading: "Sign-in and setup",
    expectedText: "Password reset links go by email only",
    extra: { "/auth/status": { setup_required: true, recovery_email_available: false } },
  },
  {
    label: "Today",
    path: "/today",
    topic: "today",
    trigger: "Today help",
    heading: "Today",
    expectedText: "Today puts finished printer beds first",
    extra: {
      "/api/v2/printer-checkoff": { results: [] },
      "/api/v2/tasks": { tasks: [], unavailable: [] },
      "/api/v2/printers": { printers: [] },
    },
  },
  {
    label: "Plan",
    path: "/builds/2/plan",
    topic: "draft-accept",
    trigger: "Plan and Accept help",
    heading: "Plan changes",
    expectedText: "The Build does not change until you accept the draft.",
    extra: {
      "/api/v2/plans/2/drafts": { profile_id: 2, drafts: [] },
      "/api/v2/plans/2/drafts/header": {
        build: { name: "Bracket kit", order_number: null, customer: null, due_date: null },
        base: { revision_id: 4, plan_version: 3 },
      },
    },
  },
  {
    label: "Checkoff",
    path: "/builds/2/checkoff",
    topic: "checkoff",
    trigger: "Checkoff help",
    heading: "Checkoff",
    expectedText: "P marks its Plate, F fills its Part",
    extra: {
      "/api/v2/plans/2/checkoff/units": {
        profile_id: 2,
        basis: null,
        plate_revision_id: null,
        parts: [],
      },
    },
  },
  {
    label: "Production",
    path: "/builds/2/production",
    topic: "send",
    trigger: "Production and Send help",
    heading: "Production and explicit Send",
    expectedText: "Upload only is selected each time Send a file opens.",
    extra: {
      "/api/v2/printer-send-queue": { items: [] },
      "/api/v2/printers": { printers: [] },
    },
  },
];

describe("Point-of-use workflow help", () => {
  it.each(POINT_OF_USE_CASES)(
    "discloses and closes $label help inline without sending mutations",
    async ({ path, trigger, heading, expectedText, extra }) => {
      const { requests } = renderRoute(path, extra);
      const button = await screen.findByRole("button", { name: trigger });
      const panelId = button.getAttribute("aria-controls");
      expect(panelId).toBeTruthy();
      expect(button.getAttribute("aria-expanded")).toBe("false");
      expect(document.getElementById(panelId!)).toBeNull();

      fireEvent.click(button);
      expect(button.getAttribute("aria-expanded")).toBe("true");
      const region = document.getElementById(panelId!)!;
      expect(region).not.toBeNull();
      expect(within(region).getByRole("heading", { level: 2, name: heading })).toBeTruthy();
      expect(region.textContent).toContain(expectedText);
      expect(region.textContent).not.toMatch(/no separate acceptance|changes save automatically/i);

      fireEvent.click(within(region).getByRole("button", { name: "Close help" }));
      await waitFor(() => expect(document.getElementById(panelId!)).toBeNull());
      expect(button.getAttribute("aria-expanded")).toBe("false");
      expect(document.activeElement).toBe(button);

      for (const [, init] of requests.mock.calls) {
        expect(init?.method ?? "GET").toBe("GET");
      }
    },
  );

  it("derives Plan and Checkoff guidance from the shared constants with no duplicate copy", () => {
    expect(WORKFLOW_TOPICS["draft-accept"].steps).toBe(PLAN_HELP);
    expect(WORKFLOW_TOPICS.checkoff.steps).toContain(CHECKOFF_KEY_SUMMARY);
  });

  it("tells users to copy unsaved Plan text before following the sign-in link", async () => {
    renderRoute("/login");
    fireEvent.click(await screen.findByRole("button", { name: "Sign-in help" }));
    expect(
      screen.getByText(
        "If your session expires and a Plan edit does not save, copy the unsaved text before following the sign-in link beside the save status.",
      ),
    ).toBeTruthy();
  });
});
