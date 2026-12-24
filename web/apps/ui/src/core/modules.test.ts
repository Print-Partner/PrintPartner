import { QueryObserver } from "@tanstack/react-query";
import { afterEach, expect, it, vi } from "vitest";
import { createQueryClient } from "../App";
import { endRequests } from "./client";
import { healthQuery } from "./modules";

afterEach(() => {
  endRequests(false);
  vi.unstubAllGlobals();
});

const health = (orders: "on" | "off") =>
  Response.json({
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
      { module: "orders", state: orders, ...(orders === "off" ? { reason: "turned_off" } : {}) },
    ],
  });

it.each([
  ["a read", () => health("off")],
  ["a read that fails and is tried again", () => Response.json({}, { status: 503 })],
])("keeps the session's Modules when it ends during %s", async (_, first) => {
  let answer = () => {};
  const asked = vi.fn(async () => health("on"));
  vi.stubGlobal("fetch", asked);
  const client = createQueryClient();
  const observer = new QueryObserver(client, { ...healthQuery, retry: 1, retryDelay: 0 });
  const stop = observer.subscribe(() => {});
  await vi.waitFor(() => expect(observer.getCurrentResult().isSuccess).toBe(true));
  const orders = () => client.getQueryData(healthQuery.queryKey)?.modules?.[0]?.state;

  asked.mockImplementationOnce(async () => {
    await new Promise<void>((resolve) => (answer = resolve));
    return first();
  });
  asked.mockImplementation(async () => health("off"));
  const reread = observer.refetch();
  await vi.waitFor(() => expect(asked).toHaveBeenCalledTimes(2));
  endRequests(true);
  answer();
  await reread;
  expect(asked).toHaveBeenCalledTimes(3);
  expect(orders()).toBe("on");
  stop();
});
