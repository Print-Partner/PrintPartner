// Launch the normal Rust executable on fresh test data. Never accept a workshop
// URL or data directory from the caller. Only create profiles for our listeners.
import { spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { startFarm } from "./farm.mjs";

if (!process.env.PP_BINARY || !process.env.RUNTIME_DIRECTORY) {
  throw Error("Run the lab launcher with PP_BINARY and a fresh private RUNTIME_DIRECTORY.");
}
process.umask(0o077);
const data = join(resolve(process.env.RUNTIME_DIRECTORY), "workshop");
// Cookies belong to a hostname, independent of the port. Use distinct loopback
// hosts so the practice workshop never receives the other session's cookie.
const practice = process.argv.includes("--practice");
const address = practice ? "127.0.0.3:17138" : "127.0.0.2:17128";
const origin = "http://" + address;
const password = randomBytes(18).toString("base64url");
const file = join(data, "login.txt");
const farm = await startFarm(practice ? 17134 : 17124);
let child;
async function setup() {
  mkdirSync(data, { mode: 0o700 });
  writeFileSync(file, password + "\n", { flag: "wx", mode: 0o600 });
  child = spawn(resolve(process.env.PP_BINARY), ["--data", data, "--listen", address, "--password-file", file], {
    env: { PATH: process.env.PATH, HOME: data, TZ: process.env.TZ },
    stdio: ["ignore", "pipe", "inherit"],
  });
  const lines = createInterface({ input: child.stdout });
  const [banner] = await Promise.race([
    once(lines, "line"),
    once(child, "exit").then(() => {
      throw Error("The workshop stopped during startup.");
    }),
  ]);
  if (banner !== "Print Partner " + origin) throw Error("Unexpected workshop address.");
  let cookie;
  async function api(path, data) {
    const response = await fetch(origin + "/api/" + path, {
      method: data ? "POST" : "GET",
      redirect: "error",
      signal: AbortSignal.timeout(8000),
      headers: { "content-type": "application/json", "x-print-partner": "1", ...(cookie ? { cookie } : {}) },
      body: JSON.stringify(data),
    });
    if (!response.ok) throw Error(`${path} failed (${response.status})`);
    if (path === "login") cookie = response.headers.get("set-cookie").split(";")[0];
    if (response.status !== 204) return response.json();
  }
  await api("login", { name: "Simulator setup", password });
  async function command(command) {
    const base = (await api("state")).state.version;
    return api("command", { command, base, request: randomUUID() });
  }
  await command({ op: "settings", settings: { integrations: ["farm"] } });
  for (const { name, size, nozzle, endpoint } of farm.snapshot()) {
    const printer = { name, driver: "moonraker", model: "Simulated CoreXY", width: size, depth: size, height: size, nozzle };
    const { id } = await command({ op: "farm", action: { kind: "printer", printer } });
    await api("connect/" + id, { enabled: true, endpoint });
    await api("status/" + id, {});
  }
  await api("logout", {});
  writeFileSync(join(data, "ready"), `Test workshop  ${origin}/#farm\nControls       ${farm.url}/\n`, {
    flag: "wx",
    mode: 0o600,
  });
  console.log("Simulated farm ready", origin + "/#farm", farm.url);
}

const stop = () => {
  if (child && child.exitCode === null && !child.killed) child.kill("SIGINT");
};
for (const signal of ["SIGTERM", "SIGINT"]) process.once(signal, stop);
try {
  await setup();
  if (child.exitCode === null && child.signalCode === null) await once(child, "exit");
} finally {
  stop();
  await farm.close();
}
