import { onlineManager } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { fetchCore } from "../core/client";
import { redirectServers } from "../core/redirectServers.test-utils";
import { routes } from "../routes";
import {
  BUSY,
  LINK_ENDED,
  MISMATCH,
  OWNER_EXISTS,
  PASSWORD_TOO_SHORT,
  REFUSED,
  RESET_INVALID,
  RESET_REQUESTED,
  TOO_MANY,
  UNREACHABLE,
  WRONG,
} from "./messages";
import { nextPath } from "./next";

/** Where the app went by loading a page afresh, which jsdom cannot do. */
const loaded = vi.hoisted(() => vi.fn<(address: string) => void>());
vi.mock("../frame/leave", () => ({ leaveTo: loaded }));

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
const problem = (status: number, detail: string) => json({ detail }, status);
const user = {
  user_id: "user-1",
  login: "owner",
  display_name: "Owner",
  email: "owner@example.com",
  provider: "email",
  is_admin: true,
  hasPassword: true,
};

type Answer = (init?: RequestInit) => Response | Promise<Response>;

/** A fake core: `answers` by path; every other path answers 401, as when signed out. */
function core(answers: Record<string, Answer>) {
  return vi.fn((path: string, init?: RequestInit) =>
    Promise.resolve().then(() => {
      const answer = answers[path.split("?")[0]];
      return answer ? answer(init) : problem(401, "refused");
    }),
  );
}

function renderAt(entries: string[], fetchImpl: ReturnType<typeof core>) {
  vi.stubGlobal("fetch", fetchImpl);
  const router = createMemoryRouter(routes, { initialEntries: entries });
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({
    queries: { ...queryClient.getDefaultOptions().queries, retry: false },
  });
  render(<App router={router} queryClient={queryClient} />);
  return { router, path: () => router.state.location.pathname + router.state.location.search };
}

const fill = async (label: string, value: string) =>
  fireEvent.change(await screen.findByLabelText(label), { target: { value } });
const sent = (fetchMock: ReturnType<typeof core>, path: string) =>
  fetchMock.mock.calls.filter(([called]) => called === path);

afterEach(() => {
  cleanup();
  loaded.mockClear();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("next", () => {
  it.each([
    ["/builds/3", "/builds/3"],
    ["/builds/3/plan?draft=1#parts", "/builds/3/plan?draft=1#parts"],
    ["/states/printers", "/states/printers"],
    // Signing in loads the page from the core, which knows only these exact spellings.
    ["/settings/", "/settings"],
    ["/Settings//#printers", "/settings#printers"],
    ["/Library/Ab1/", "/library/Ab1"],
    ["/BUILDS/3/Plan/?draft=1#Parts", "/builds/3/plan?draft=1#Parts"],
    ["/%73ettings", "/settings"],
    ["/library/a%20b", "/library/a%20b"],
    ["/", "/"],
  ])("follows %s", (raw, expected) => expect(nextPath(raw, routes)).toBe(expected));

  it.each([
    null,
    "",
    "//example.com",
    "https://example.com",
    "/\\example.com",
    "/\texample.com",
    "builds/3",
    "/login",
    "/setup",
    "/forgot-password",
    "/RESET-PASSWORD/?token=fixture",
    "/%72eset-password?token=fixture",
    "/LOGIN",
    "/Setup",
    "/login/",
    "/.//",
    "/%2e//",
    "/..//?x#y",
    "/nope/nothing",
    "/library/a.b",
    "/library/a%2Eb",
    "/library/a%",
  ])("ignores %s and opens Today", (raw) => expect(nextPath(raw, routes)).toBe("/today"));
});

describe("password recovery", () => {
  const status = () => json({ setup_required: false, recovery_email_available: true });
  const link = "/reset-password?token=fixture-token";

  it.each(["owner@example.test", "absent@example.test"])(
    "shows the same confirmation for %s and never displays a development link",
    async (email) => {
      const fetchMock = core({
        "/auth/status": status,
        "/auth/forgot-password": () => json({
          ok: true,
          message: "Server text is not displayed.",
          ...(email.startsWith("owner") && { dev_reset_url: "/reset-password?token=never-display" }),
        }),
      });
      renderAt(["/login"], fetchMock);
      fireEvent.click(await screen.findByRole("link", { name: "Forgot password?" }));
      await fill("Email", email);
      fireEvent.click(screen.getByRole("button", { name: "Request reset link" }));
      expect((await screen.findByRole("status")).textContent).toBe(RESET_REQUESTED);
      expect(screen.queryByText(/never-display|Server text/)).toBeNull();
      expect(screen.getAllByRole("link").map((item) => item.getAttribute("href"))).toEqual(["/login"]);
      const [[, request]] = sent(fetchMock, "/auth/forgot-password");
      expect(JSON.parse(String(request?.body))).toEqual({ email });
    },
  );

  it("does not promise an email when the installation has no mail transport", async () => {
    const fetchMock = core({ "/auth/status": () => json({ setup_required: false }) });
    renderAt(["/forgot-password"], fetchMock);
    await screen.findByText("Password reset email is not configured for this installation.");
    expect(screen.queryByLabelText("Email")).toBeNull();
    expect(sent(fetchMock, "/auth/forgot-password")).toHaveLength(0);
  });

  it("offers a new link when the credential is missing", async () => {
    const fetchMock = core({ "/auth/status": status });
    renderAt(["/reset-password"], fetchMock);
    expect((await screen.findByRole("alert")).textContent).toBe(RESET_INVALID);
    expect(screen.getByRole("link", { name: "Request a new reset link" }).getAttribute("href"))
      .toBe("/forgot-password");
    expect(sent(fetchMock, "/auth/reset-password")).toHaveLength(0);
  });

  it("removes the token from browser history before submitting and opens Today on success", async () => {
    const fetchMock = core({
      "/auth/status": status,
      "/auth/reset-password": () => json({ ok: true, user }),
      "/health": () => json({}),
    });
    const { path, router } = renderAt(["/login", link], fetchMock);
    await fill("New password", "new-password");
    await fill("New password again", "new-password");
    expect(path()).toBe("/reset-password");
    expect(router.state.location.state).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Reset password" }));
    await waitFor(() => expect(path()).toBe("/today"));
    const [[, request]] = sent(fetchMock, "/auth/reset-password");
    expect(JSON.parse(String(request?.body))).toEqual({ token: "fixture-token", password: "new-password" });
    expect(request?.redirect).toBe("manual");
    await act(async () => { await router.navigate(-1); });
    expect(path()).toBe("/login");
  });

  it.each([307, 308] as const)(
    "does not follow a %i redirect on password reset and reports the outcome as unconfirmed",
    async (redirectStatus) => {
      const servers = await redirectServers({ ok: true, user });
      try {
        servers.redirectWith(redirectStatus);
        const fetchMock = core({
          "/auth/status": status,
          "/auth/reset-password": (init) => servers.forward("/auth/reset-password", init),
        });
        const { path } = renderAt([link], fetchMock);
        await fill("New password", "new-password");
        await fill("New password again", "new-password");
        fireEvent.click(screen.getByRole("button", { name: "Reset password" }));
        expect((await screen.findByRole("alert")).textContent).toBe(
          "Print Partner couldn't confirm the password change. Try signing in with your new password before requesting another link.",
        );
        expect(path()).toBe("/reset-password");
        expect(servers.first).toEqual(["POST /auth/reset-password"]);
        expect(servers.destination).toEqual([]);
      } finally {
        await servers.close();
      }
    },
  );

  it("treats a rejected token as invalid or expired and stops submitting it", async () => {
    const fetchMock = core({
      "/auth/status": status,
      "/auth/reset-password": () => json({ code: "reset_link_invalid" }, 400),
    });
    renderAt([link], fetchMock);
    await fill("New password", "new-password");
    await fill("New password again", "new-password");
    fireEvent.click(screen.getByRole("button", { name: "Reset password" }));
    expect((await screen.findByRole("alert")).textContent).toBe(RESET_INVALID);
    expect(screen.queryByRole("button", { name: "Reset password" })).toBeNull();
    expect(screen.getByRole("link", { name: "Request a new reset link" }).getAttribute("href"))
      .toBe("/forgot-password");
  });

  it.each([
    ["short", "short", PASSWORD_TOO_SHORT],
    ["new-password", "other-password", MISMATCH],
  ])("does not send a locally rejected password", async (password, confirm, message) => {
    const fetchMock = core({ "/auth/status": status });
    renderAt([link], fetchMock);
    await fill("New password", password);
    await fill("New password again", confirm);
    fireEvent.click(screen.getByRole("button", { name: "Reset password" }));
    expect((await screen.findByRole("alert")).textContent).toBe(message);
    expect(sent(fetchMock, "/auth/reset-password")).toHaveLength(0);
  });
});

describe("first run", () => {
  it("goes from the sign-in address to setup, creates the owner and opens Today", async () => {
    const fetchMock = core({
      "/auth/status": () => json({ setup_required: true }),
      "/auth/register": () => json({ user }),
      "/health": () => json({}),
    });
    const { path } = renderAt(["/login?next=%2Fbuilds%2F3"], fetchMock);
    await screen.findByRole("heading", { name: "Set up Print Partner" });
    await fill("Email", "owner@example.com");
    await fill("Password", "password-1234");
    await fill("Password again", "password-1234");
    fireEvent.click(screen.getByRole("button", { name: "Create account" }));
    await waitFor(() => expect(path()).toBe("/today"));
    const [[, init]] = sent(fetchMock, "/auth/register");
    expect(JSON.parse(String(init?.body))).toEqual({
      email: "owner@example.com",
      password: "password-1234",
    });
  });

  it("refuses two different passwords without sending them", async () => {
    const fetchMock = core({ "/auth/status": () => json({ setup_required: true }) });
    renderAt(["/setup"], fetchMock);
    await fill("Email", "owner@example.com");
    await fill("Password", "password-1234");
    await fill("Password again", "password-9999");
    fireEvent.click(screen.getByRole("button", { name: "Create account" }));
    expect((await screen.findByRole("alert")).textContent).toBe(MISMATCH);
    expect(screen.getByLabelText("Password again").getAttribute("aria-invalid")).toBe("true");
    expect(sent(fetchMock, "/auth/register")).toEqual([]);
  });

  it("keeps what is typed when the network drops and comes back", async () => {
    let up = true;
    const fetchMock = core({
      "/auth/status": () => (up ? json({ setup_required: true }) : problem(503, "down")),
    });
    renderAt(["/setup"], fetchMock);
    await fill("Email", "owner@example.com");
    up = false;
    await act(async () => {
      onlineManager.setOnline(false);
      onlineManager.setOnline(true);
      await new Promise((settled) => setTimeout(settled, 20));
    });
    expect(screen.getByLabelText<HTMLInputElement>("Email").value).toBe("owner@example.com");
  });

  it("points to sign-in when the core confirms an owner already exists", async () => {
    // Setup was required when the screen opened; another tab created the owner since.
    const status = [true, false];
    const fetchMock = core({
      "/auth/status": () => json({ setup_required: status.shift() ?? false }),
      "/auth/register": () => problem(403, "refused"),
    });
    renderAt(["/setup"], fetchMock);
    await fill("Email", "owner@example.com");
    await fill("Password", "password-1234");
    await fill("Password again", "password-1234");
    fireEvent.click(await screen.findByRole("button", { name: "Create account" }));
    expect((await screen.findByRole("alert")).textContent).toBe(OWNER_EXISTS);
    expect(screen.getByRole("link", { name: "Go to sign-in" }).getAttribute("href")).toBe("/login");
  });

  it("does not claim an owner exists when the auth guard refuses the register", async () => {
    // Still no account: the 403 came from the origin, host or loopback check.
    const fetchMock = core({
      "/auth/status": () => json({ setup_required: true }),
      "/auth/register": () => problem(403, "refused"),
    });
    renderAt(["/setup"], fetchMock);
    await fill("Email", "owner@example.com");
    await fill("Password", "password-1234");
    await fill("Password again", "password-1234");
    fireEvent.click(await screen.findByRole("button", { name: "Create account" }));
    expect((await screen.findByRole("alert")).textContent).toBe(REFUSED);
    expect(screen.queryByRole("link", { name: "Go to sign-in" })).toBeNull();
  });

  it("does not claim an owner exists when a 403's status read is redirected", async () => {
    const servers = await redirectServers({ setup_required: false });
    try {
      servers.redirectWith(307);
      let reads = 0;
      renderAt(["/setup"], core({
        "/auth/status": (init) => (++reads === 1 ? json({ setup_required: true }) : servers.forward("/auth/status", init)),
        "/auth/register": () => problem(403, "refused"),
      }));
      for (const [k, v] of [["Email", "owner@example.com"], ["Password", "password-1234"], ["Password again", "password-1234"]]) await fill(k, v);
      fireEvent.click(await screen.findByRole("button", { name: "Create account" }));
      expect((await screen.findByRole("alert")).textContent).toBe(REFUSED);
      expect(screen.queryByRole("link", { name: "Go to sign-in" })).toBeNull();
      expect(servers.first).toEqual(["GET /auth/status"]);
      expect(servers.destination).toEqual([]);
    } finally { await servers.close(); }
  });

  it("shows unreachable and stays on sign-in when POST /auth/login is redirected", async () => {
    const servers = await redirectServers({ user });
    try {
      servers.redirectWith(307);
      const { path } = renderAt(["/login"], core({
        "/auth/status": () => json({ setup_required: false }),
        "/auth/login": (init) => servers.forward("/auth/login", init),
      }));
      await fill("Email", "owner@example.com");
      await fill("Password", "password-1234");
      fireEvent.click(await screen.findByRole("button", { name: "Sign in" }));
      expect((await screen.findByRole("alert")).textContent).toBe(UNREACHABLE);
      expect(path()).toBe("/login");
      expect(servers.first).toEqual(["POST /auth/login"]);
      expect(servers.destination).toEqual([]);
    } finally { await servers.close(); }
  });

  it("sends an owner who already set up to sign-in", async () => {
    const { path } = renderAt(
      ["/setup"],
      core({ "/auth/status": () => json({ setup_required: false }) }),
    );
    await screen.findByRole("heading", { name: "Sign in" });
    expect(path()).toBe("/login");
  });
});

describe("sign-in", () => {
  const signIn = async () => {
    await fill("Email", "owner@example.com");
    await fill("Password", "password-1234");
    fireEvent.click(await screen.findByRole("button", { name: "Sign in" }));
  };

  it("returns to the page in next", async () => {
    const fetchMock = core({
      "/auth/status": () => json({ setup_required: false }),
      "/auth/login": () => json({ user }),
      "/health": () => json({}),
      "/api/v2/plans/3": () => json({}),
    });
    const { path } = renderAt(["/login?next=%2Fbuilds%2F3"], fetchMock);
    await screen.findByRole("heading", { name: "Sign in" });
    // Nothing is filled in from the core, and the heading takes focus for screen readers.
    expect((await screen.findByLabelText<HTMLInputElement>("Email")).value).toBe("");
    expect(document.activeElement).toBe(screen.getByRole("heading", { name: "Sign in" }));
    await signIn();
    await waitFor(() => expect(path()).toBe("/builds/3"));
  });

  it("keeps the original Build destination on a round trip through recovery", async () => {
    const next = "/builds/3?tab=parts#inventory";
    const fetchMock = core({
      "/auth/status": () => json({ setup_required: false }),
      "/auth/login": () => json({ user }),
      "/health": () => json({}),
      "/api/v2/plans/3": () => json({}),
    });
    const { router } = renderAt([`/login?next=${encodeURIComponent(next)}`], fetchMock);
    fireEvent.click(await screen.findByRole("link", { name: "Forgot password?" }));
    fireEvent.click(await screen.findByRole("link", { name: "Back to sign-in" }));
    await signIn();
    await waitFor(() => {
      const { pathname, search, hash } = router.state.location;
      expect(pathname + search + hash).toBe(next);
    });
  });

  it.each(["//example.com", "https://example.com"])("ignores next=%s", async (next) => {
    const { path } = renderAt(
      [`/login?next=${encodeURIComponent(next)}`],
      core({
        "/auth/status": () => json({ setup_required: false }),
        "/auth/login": () => json({ user }),
        "/health": () => json({}),
      }),
    );
    await signIn();
    await waitFor(() => expect(path()).toBe("/today"));
  });

  it.each([
    [401, WRONG],
    [429, TOO_MANY],
    [503, BUSY],
    [502, UNREACHABLE],
  ])("says what a %i means and stays signed out", async (status, message) => {
    const { path } = renderAt(
      ["/login"],
      core({
        "/auth/status": () => json({ setup_required: false }),
        "/auth/login": () => problem(status, "refused"),
      }),
    );
    await signIn();
    expect((await screen.findByRole("alert")).textContent).toBe(message);
    expect(path()).toBe("/login");
  });

  it("offers a retry while the core cannot be reached", async () => {
    let up = false;
    const fetchMock = vi.fn(() =>
      up ? Promise.resolve(json({ setup_required: false })) : Promise.reject(new TypeError("down")),
    );
    vi.stubGlobal("fetch", fetchMock);
    const router = createMemoryRouter(routes, { initialEntries: ["/login"] });
    render(<App router={router} queryClient={createQueryClient()} />);
    expect((await screen.findByRole("alert")).textContent).toBe(UNREACHABLE);
    up = true;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("button", { name: "Sign in" })).toBeTruthy();
  });

  it("asks for a new link when the browser is no longer admitted", async () => {
    renderAt(["/login"], core({}));
    expect((await screen.findByRole("alert")).textContent).toBe(LINK_ENDED);
  });
});

describe("signed out", () => {
  const NOT_FINISHED = "Sign-out did not finish. Try again.";
  /** The Builds page, with `answer` to Sign out, and a write that comes while it is on its way. */
  async function signOutWith(answer: (press: number) => Response | Promise<Response>) {
    let presses = 0;
    const fetchMock = core({
      "/health": () => json({}),
      "/auth/status": () => json({ setup_required: false }),
      "/api/v2/plans": () => json({ profiles: [] }),
      "/api/v2/tasks": () => json({ tasks: [], unavailable: [] }),
      "/auth/logout": () => answer((presses += 1)),
    });
    const { path } = renderAt(["/builds"], fetchMock);
    const button = await screen.findByRole("button", { name: "Sign out" });
    fireEvent.click(button);
    const write = () => fetchCore("/api/v2/plans", { method: "POST" });
    const waiting = write().then(
      () => "sent",
      (error: Error & { detail?: string }) => error.detail,
    );
    const posts = () =>
      fetchMock.mock.calls.filter(([, init]) => init?.method === "POST").map(([called]) => called);
    return { path, button, write, waiting, posts };
  }

  it.each([
    ["was lost", () => Promise.reject(new TypeError("Failed to fetch"))],
    ["was cut off", () => new Response('{"ok":', { status: 200 })],
    ["was a server error", () => problem(503, "refused")],
  ])("sends no write after a sign-out whose answer %s, until it is pressed again", async (_, lost) => {
    const { path, button, write, waiting, posts } = await signOutWith((press) =>
      press === 1 ? lost() : json({ ok: true }),
    );
    expect((await screen.findByRole("alert")).textContent).toBe(
      `${NOT_FINISHED} This page now saves and sends nothing. To keep working here, reload it.`,
    );
    expect(path()).toBe("/builds");
    const refused = "Sign-out did not finish, so this try was not sent. Reload the page to go on.";
    expect(await waiting).toBe(refused);
    await expect(write()).rejects.toMatchObject({ detail: refused, sent: false });
    expect(posts()).toEqual(["/auth/logout"]);
    fireEvent.click(button);
    await screen.findByText("You signed out.");
    expect(posts()).toEqual(["/auth/logout", "/auth/logout"]);
  });

  it("sends the writes that waited once the core refused to sign out", async () => {
    const { path, waiting, posts } = await signOutWith(() => problem(403, "refused"));
    expect((await screen.findByRole("alert")).textContent).toBe(NOT_FINISHED);
    expect(await waiting).toBe("sent");
    expect(posts()).toEqual(["/auth/logout", "/api/v2/plans"]);
    expect(path()).toBe("/builds");
  });

  it("loads the next page afresh after a sign-out whose answer was lost", async () => {
    await signOutWith(() => Promise.reject(new TypeError("Failed to fetch")));
    await screen.findByRole("alert");
    fireEvent.click(screen.getByRole("link", { name: "Settings" }));
    await waitFor(() => expect(loaded.mock.calls).toEqual([["/settings"]]));
  });

  it("opens sign-in with next when a read answers 401", async () => {
    const { path } = renderAt(["/builds/3"], core({ "/health": () => json({}) }));
    await waitFor(() => expect(path()).toBe("/login?next=%2Fbuilds%2F3"));
  });

  it("signs out in place of the page, and Back loads the page before afresh", async () => {
    let signedIn = true;
    const answers: Record<string, Answer> = {
      "/health": () => json({}),
      "/auth/status": () => json({ setup_required: false }),
      "/auth/logout": () => {
        signedIn = false;
        return json({ ok: true });
      },
    };
    // Every other read answers while signed in and refuses afterwards.
    const fetchMock = vi.fn((path: string, init?: RequestInit) =>
      Promise.resolve().then(() => {
        const answer = answers[path.split("?")[0]];
        if (answer) return answer(init);
        return signedIn ? json({}) : problem(401, "refused");
      }),
    );
    const { router, path } = renderAt(["/today", "/builds"], fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Sign out" }));
    await screen.findByText("You signed out.");
    expect(path()).toBe("/login");
    const before = fetchMock.mock.calls.length;
    await act(() => router.navigate(-1));
    expect(loaded.mock.calls).toEqual([["/today"]]);
    // What this load of the app still shows until then asks the core for nothing. The sign-in
    // screen's own read, which needs no session, can still be on its way.
    const open = ["/health", "/auth/status"];
    expect(fetchMock.mock.calls.slice(before).filter(([url]) => !open.includes(url))).toEqual([]);
  });

  it("loads the app afresh after signing in where a session ended", async () => {
    const fetchMock = core({
      "/health": () => json({}),
      "/auth/status": () => json({ setup_required: false }),
      "/auth/login": () => json({ ok: true, user }),
    });
    const { path } = renderAt(["/builds#top"], fetchMock);
    await waitFor(() => expect(path()).toBe("/login?next=%2Fbuilds%23top"));
    await fill("Email", "owner@example.com");
    await fill("Password", "a long password");
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
    await waitFor(() => expect(loaded.mock.calls).toEqual([["/builds#top"]]));
    expect(sent(fetchMock, "/auth/login")).toHaveLength(1);
  });
});
