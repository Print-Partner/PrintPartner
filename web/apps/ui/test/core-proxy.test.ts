// @vitest-environment node
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { CORE_PATHS, coreProxy, originBridge } from "../core-proxy";

describe("dev server core proxy", () => {
  it("forwards nothing when PP_UI_CORE_URL is unset or blank", () => {
    expect(coreProxy({})).toEqual({});
    expect(coreProxy({ PP_UI_CORE_URL: "  " })).toEqual({});
  });

  it("ignores the legacy Node target variable", () => {
    expect(coreProxy({ VITE_DEV_API_TARGET: "http://127.0.0.1:18765" })).toEqual({});
  });

  it("sends every core path to the configured Rust core only", () => {
    const proxy = coreProxy({ PP_UI_CORE_URL: "http://127.0.0.1:8080" });
    expect(Object.keys(proxy)).toEqual([...CORE_PATHS]);
    for (const options of Object.values(proxy)) {
      expect(options.target).toBe("http://127.0.0.1:8080");
    }
    expect(proxy["/ws"].ws).toBe(true);
    expect(proxy["/api"].ws).toBe(false);
    expect(proxy["/settings/devices"].ws).toBe(false);
    expect(proxy["/settings"]).toBeUndefined();
  });

  it.each([
    "127.0.0.1:8080",
    "ftp://127.0.0.1",
    "http://127.0.0.1:8080/api",
    "http://user:pw@127.0.0.1",
    "not a url",
  ])("rejects %j", (value) => {
    expect(() => coreProxy({ PP_UI_CORE_URL: value })).toThrow(
      /PP_UI_CORE_URL must be an http\(s\) origin/,
    );
  });

  it("presents the core's origin for loopback browsers and leaves other origins alone", () => {
    const listeners: Record<string, (proxyReq: unknown, req: unknown) => void> = {};
    const fakeProxy = {
      on: (event: string, listener: (proxyReq: unknown, req: unknown) => void) => {
        listeners[event] = listener;
      },
    };
    originBridge("http://127.0.0.1:8080")(fakeProxy as never, {});
    expect(Object.keys(listeners).sort()).toEqual(["proxyReq", "proxyReqWs"]);
    const forward = (origin: string | undefined, host = "127.0.0.1:5174") => {
      const set: Record<string, string> = {};
      for (const listener of Object.values(listeners)) {
        listener(
          { setHeader: (name: string, value: string) => (set[name] = value) },
          { headers: { origin, host } },
        );
      }
      return set.origin;
    };
    expect(forward("http://127.0.0.1:5174")).toBe("http://127.0.0.1:8080");
    expect(forward("http://localhost:5174", "localhost:5174")).toBe("http://127.0.0.1:8080");
    // Another local page on a different port must not borrow the core's origin.
    expect(forward("http://127.0.0.1:9000")).toBeUndefined();
    expect(forward("http://localhost:5174")).toBeUndefined();
    expect(forward("http://evil.example")).toBeUndefined();
    expect(forward("http://127.0.0.1.evil.example")).toBeUndefined();
    expect(forward(undefined)).toBeUndefined();
    expect(forward("http://127.0.0.1:5174", "")).toBeUndefined();
  });

  it("wires the origin bridge into every proxied path", () => {
    const proxy = coreProxy({ PP_UI_CORE_URL: "http://127.0.0.1:8080" });
    for (const options of Object.values(proxy)) expect(typeof options.configure).toBe("function");
  });

  it("has no Node API target in the Vite config", () => {
    const config = readFileSync(new URL("../vite.config.ts", import.meta.url), "utf8");
    expect(config).not.toMatch(/18765|VITE_DEV_API_TARGET|apps\/server/);
  });
});
