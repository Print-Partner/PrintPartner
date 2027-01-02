import assert from "node:assert/strict";
import { Buffer } from "node:buffer";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { request as httpRequest } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import process from "node:process";
import { after, before, describe, it } from "node:test";
import { setTimeout } from "node:timers";
import { URL, fileURLToPath } from "node:url";
import { startFarm } from "./farm.mjs";
import { filePart, startSimulator } from "./moonraker-sim.mjs";

const KEY = "sim-key-canary-5b1e";
const QUERY = "/printer/objects/query?print_stats&virtual_sdcard&display_status&extruder&heater_bed";
const GCODE = Buffer.from("G28\nG1 X10 Y10\n; contents-canary\n");

/** One request; resolves {status, body} or rejects when the connection closes unanswered. */
function call(port, method, path, { key, body, type } = {}) {
  return new Promise((resolve, reject) => {
    const headers = { connection: "close" };
    if (key) headers["x-api-key"] = key;
    if (type) headers["content-type"] = type;
    const req = httpRequest({ host: "127.0.0.1", port, method, path, headers }, (res) => {
      const chunks = [];
      res.on("data", (chunk) => chunks.push(chunk));
      res.on("end", () => {
        const text = Buffer.concat(chunks).toString();
        resolve({ status: res.statusCode, body: text ? JSON.parse(text) : null });
      });
    });
    req.on("error", reject);
    req.end(body);
  });
}

function multipart(name, bytes) {
  const boundary = "----sim-boundary";
  const body = Buffer.concat([
    Buffer.from(`--${boundary}\r\nContent-Disposition: form-data; name="root"\r\n\r\ngcodes\r\n`),
    Buffer.from(`--${boundary}\r\nContent-Disposition: form-data; name="file"; filename="${name}"\r\nContent-Type: application/octet-stream\r\n\r\n`),
    bytes,
    Buffer.from(`\r\n--${boundary}--\r\n`),
  ]);
  return { body, type: `multipart/form-data; boundary=${boundary}` };
}

describe("moonraker simulator", () => {
  let sim;
  const printer = (method, path, options = {}) => call(sim.printerPort, method, path, { key: KEY, ...options });
  const control = (method, path, body) =>
    call(sim.controlPort, method, path, body ? { body: JSON.stringify(body), type: "application/json" } : {});
  const upload = (name, bytes = GCODE) => printer("POST", "/server/files/upload", multipart(name, bytes));

  before(async () => {
    sim = await startSimulator({ apiKey: KEY });
  });
  after(() => sim.close());

  it("answers server info and a standby status, and refuses a request without the key", async () => {
    const info = await printer("GET", "/server/info");
    assert.equal(info.body.result.klippy_state, "ready");
    const status = await printer("GET", QUERY);
    assert.equal(status.body.result.status.print_stats.state, "standby");
    assert.equal((await call(sim.printerPort, "GET", "/server/info", { key: "wrong" })).status, 401);
    assert.equal((await call(sim.printerPort, "GET", QUERY)).status, 401);
    const log = (await control("GET", "/_sim/log")).body;
    assert.equal(log.counts.unauthorized, 2);
    assert.doesNotMatch(JSON.stringify(log), new RegExp(KEY));
  });

  it("stores an upload by name, size and hash only, and a start only changes its own state", async () => {
    const stored = await upload("bracket.gcode");
    assert.equal(stored.status, 201);
    assert.deepEqual(stored.body.result.item, { path: "bracket.gcode", root: "gcodes" });
    assert.equal((await printer("POST", "/printer/print/start?filename=missing.gcode")).status, 400);
    assert.equal((await printer("POST", "/printer/print/start?filename=bracket.gcode")).body.result, "ok");
    assert.equal((await printer("POST", "/printer/print/start?filename=bracket.gcode")).status, 400);
    const status = (await printer("GET", QUERY)).body.result.status;
    assert.equal(status.print_stats.state, "printing");
    assert.equal(status.print_stats.filename, "bracket.gcode");
    const log = (await control("GET", "/_sim/log")).body;
    assert.deepEqual(log.files, [
      { name: "bracket.gcode", size: GCODE.length, sha256: createHash("sha256").update(GCODE).digest("hex"), uploads: 1 },
    ]);
    assert.equal(log.counts.starts, 1);
    assert.doesNotMatch(JSON.stringify(log), /contents-canary/);
    const listed = (await printer("GET", "/server/files/list?root=gcodes")).body.result;
    assert.deepEqual(listed.map((file) => file.path), ["bracket.gcode"]);
  });

  it("takes state and progress from the control port, and refuses values it cannot report", async () => {
    await control("POST", "/_sim/state", { state: "printing", progress: 0.4 });
    const status = (await printer("GET", QUERY)).body.result.status;
    assert.equal(status.virtual_sdcard.progress, 0.4);
    assert.equal((await control("POST", "/_sim/state", { state: "melting" })).status, 400);
    assert.equal((await control("POST", "/_sim/state", { state: "complete", progress: 2 })).status, 400);
    await control("POST", "/_sim/state", { state: "complete", progress: 1 });
    assert.equal((await printer("GET", QUERY)).body.result.status.print_stats.state, "complete");
  });

  it("closes every printer connection while offline, and keeps the control port", async () => {
    await control("POST", "/_sim/state", { state: "offline" });
    await assert.rejects(printer("GET", "/server/info"));
    assert.equal((await control("GET", "/_sim/log")).body.state, "offline");
    await control("POST", "/_sim/state", { state: "standby", progress: 0 });
    assert.equal((await printer("GET", "/server/info")).status, 200);
  });

  it("loses one upload answer after storing the file, then answers again", async () => {
    await control("POST", "/_sim/fault", { fault: "lose-upload" });
    await assert.rejects(upload("lost.gcode"));
    const log = (await control("GET", "/_sim/log")).body;
    assert.equal(log.files.find((file) => file.name === "lost.gcode").uploads, 1);
    assert.equal(log.fault, null);
    assert.equal((await upload("lost.gcode")).status, 201);
  });

  it("loses one start answer after starting, answers 500 once, and answers late once", async () => {
    await control("POST", "/_sim/fault", { fault: "lose-start" });
    await assert.rejects(printer("POST", "/printer/print/start?filename=lost.gcode"));
    assert.equal((await control("GET", "/_sim/log")).body.state, "printing");
    await control("POST", "/_sim/fault", { fault: "error-500", path: "/server/info" });
    assert.equal((await printer("GET", QUERY)).status, 200);
    assert.equal((await printer("GET", "/server/info")).status, 500);
    assert.equal((await printer("GET", "/server/info")).status, 200);
    await control("POST", "/_sim/fault", { fault: "late", ms: 150 });
    const started = Date.now();
    assert.equal((await printer("GET", "/server/info")).status, 200);
    assert.ok(Date.now() - started >= 140);
    assert.equal((await control("POST", "/_sim/fault", { fault: "explode" })).status, 400);
  });
});

describe("moonraker simulator upload limit", () => {
  it("refuses an upload over the limit with 413, not a reset, and stores nothing", async () => {
    const small = await startSimulator({ apiKey: KEY, maxUpload: 64 });
    try {
      const { body, type } = multipart("big.gcode", Buffer.alloc(8 * 1024 * 1024, 71));
      const answer = await call(small.printerPort, "POST", "/server/files/upload", { key: KEY, body, type });
      assert.equal(answer.status, 413);
      const log = (await call(small.controlPort, "GET", "/_sim/log")).body;
      assert.deepEqual(log.files, []);
      assert.equal(log.counts.uploads, 0);
    } finally {
      await small.close();
    }
  });
});

describe("filePart", () => {
  it("finds the file part and ignores the other fields", async () => {
    const { body, type } = multipart("a b.gcode", GCODE);
    const part = await filePart(body, type);
    assert.equal(part.name, "a b.gcode");
    assert.deepEqual(part.bytes, GCODE);
    assert.equal(await filePart(body, "multipart/form-data"), null);
  });
});

describe("local Moonraker lab", () => {
  const controls = { "x-pp-simulator": "1" };

  it("keeps three profiles independent and rejects foreign, stale and offline commands", async (t) => {
    const farm = await startFarm(0);
    t.after(farm.close);
    const url = farm.url + "/api/printers";
    const act = (suffix, headers = controls) => fetch(url + suffix, { method: "POST", headers });
    const initial = await (await fetch(url, { headers: controls })).json();
    assert.deepEqual(initial.map((m) => [m.name, m.state, m.progress]), [
      ["Sim Aspen", "standby", 0], ["Sim Birch", "printing", 0.38], ["Sim Cedar", "paused", 0.64],
    ]);
    const [aspen, birch, cedar] = initial;
    const foreign = { origin: "https://example.invalid" };
    assert.equal((await act("/0/sample", {})).status, 403);
    assert.equal((await act("/0/sample", { ...controls, ...foreign })).status, 403);
    assert.equal((await fetch(aspen.endpoint + QUERY, { headers: foreign })).status, 403);
    assert.equal((await act("/0/pause")).status, 409);
    assert.equal((await act("/2/offline")).status, 200);
    await assert.rejects(call(Number(new URL(cedar.endpoint).port), "GET", QUERY), { code: "ECONNRESET" });
    assert.equal((await act("/2/resume")).status, 409);
    assert.equal((await act("/2/reconnect")).status, 200);
    assert.deepEqual(farm.snapshot(), initial);
    const read = async (p, path) => (await (await fetch(p.endpoint + path)).json()).result;
    assert.equal((await read(cedar, "/printer/info")).hostname, "sim-cedar");
    assert.equal((await read(cedar, QUERY)).status.configfile.settings.extruder.nozzle_diameter, 0.6);
    for (let i = 0; i < 7; i++) assert.equal((await act("/1/advance")).status, 200);
    const finished = (await read(birch, QUERY)).status;
    assert.equal(finished.display_status.progress, 1);
    assert.equal(finished.print_stats.state, "complete");
    assert.equal((await act("/1/advance")).status, 409);
    assert.deepEqual(farm.snapshot()[0], aspen);
  });

  it("runs one timer per print and freezes during pauses and outages without catching up", async (t) => {
    t.mock.timers.enable({ apis: ["setInterval"] });
    const farm = await startFarm(0);
    t.after(farm.close);
    const birch = () => farm.snapshot()[1];
    const act = async (action, status = 200) => {
      const r = await fetch(farm.url + "/api/printers/1/" + action, { method: "POST", headers: controls });
      assert.equal(r.status, status, action);
      await r.json();
    };
    const tick = (seconds) => t.mock.timers.tick(seconds * 1000);
    tick(10);
    assert.equal(birch().progress, 0.38);
    await act("time");
    await act("time", 409);
    tick(2);
    const report = await (await fetch(birch().endpoint + QUERY)).json();
    assert.equal(report.result.status.display_status.progress, 0.4);
    await act("pause");
    tick(25);
    assert.equal(birch().progress, 0.4);
    await act("resume");
    tick(1);
    await act("offline");
    tick(80);
    await act("reconnect");
    assert.equal(birch().progress, 0.41);
    await act("advance");
    tick(1);
    assert.equal(birch().progress, 0.52);
    await act("manual");
    tick(100);
    assert.equal(birch().progress, 0.52);
    await act("time");
    tick(48);
    assert.equal(birch().state, "complete");
    assert.equal(birch().progress, 1);
    assert.equal(birch().timed, false);
    for (const action of ["cancel", "fail", "finish"]) {
      await act("clear");
      await act("time", 409);
      await act("sample");
      tick(5);
      assert.equal(birch().progress, 0);
      await act("time");
      await act(action);
      assert.equal(birch().timed, false);
    }
    assert.equal(farm.snapshot()[2].progress, 0.64);
    assert.equal(birch().uploads, 0);
    assert.equal(birch().starts, 0);
  });

  it("starts only on an explicit flag and counts a lost response exactly once", async (t) => {
    const farm = await startFarm(0);
    t.after(farm.close);
    const aspen = () => farm.snapshot()[0];
    const send = (...flags) => {
      const body = new FormData();
      body.set("root", "gcodes");
      body.set("file", new Blob(['; name="print"\r\n\r\ntrue\r\n; contents-canary']), "part.gcode");
      for (const flag of flags) body.append("print", flag);
      return fetch(aspen().endpoint + "/server/files/upload", { method: "POST", body });
    };
    assert.equal((await send("false", "true")).status, 400);
    assert.equal((await send("maybe")).status, 400);
    assert.equal(aspen().uploads, 0);
    const stored = await (await send("false")).json();
    assert.deepEqual(stored.item, { path: "part.gcode", root: "gcodes" });
    assert.equal(stored.print_started, false);
    assert.deepEqual(aspen().lastUpload, { name: "part.gcode", started: false, dropped: false });
    assert.equal(aspen().state, "standby");
    const started = await (await send("true")).json();
    assert.equal(started.print_started, true);
    assert.equal(aspen().state, "printing");
    assert.equal((await send("true")).status, 409);
    assert.deepEqual(aspen().lastUpload, { name: "part.gcode", started: true, dropped: false });
    assert.equal(aspen().uploads, 2);
    const act = (action) => fetch(farm.url + "/api/printers/0/" + action, { method: "POST", headers: controls });
    assert.equal((await act("cancel")).status, 200);
    assert.equal((await act("drop")).status, 200);
    await assert.rejects(send("true"), /fetch failed/);
    assert.deepEqual(aspen().lastUpload, { name: "part.gcode", started: true, dropped: true });
    assert.equal(aspen().armed, false);
    assert.equal(aspen().uploads, 3);
    assert.equal(aspen().starts, 2);
    assert.equal(aspen().state, "printing");
    assert.doesNotMatch(JSON.stringify(farm.snapshot()), /contents-canary/);
  });
});

describe("moonraker simulator command", () => {
  it("reads the key from a file, prints its ports, never the key, and stops on SIGTERM", async () => {
    const dir = mkdtempSync(join(tmpdir(), "moonraker-sim-"));
    const keyFile = join(dir, "key");
    writeFileSync(keyFile, `${KEY}\n`);
    const script = fileURLToPath(new URL("./moonraker-sim.mjs", import.meta.url));
    const child = spawn(process.execPath, [script, "--api-key-file", keyFile], { stdio: ["ignore", "pipe", "pipe"] });
    let output = "";
    child.stdout.on("data", (chunk) => (output += chunk));
    child.stderr.on("data", (chunk) => (output += chunk));
    try {
      while (!output.includes("\n")) await new Promise((resolve) => setTimeout(resolve, 20));
      const ports = JSON.parse(output.split("\n")[0]);
      assert.equal((await call(ports.printer_port, "GET", "/server/info", { key: KEY })).status, 200);
      assert.equal((await call(ports.printer_port, "GET", "/server/info")).status, 401);
      const exit = new Promise((resolve) => child.once("exit", resolve));
      child.kill("SIGTERM");
      assert.equal(await exit, 0);
      assert.doesNotMatch(output, new RegExp(KEY));
    } finally {
      child.kill("SIGKILL");
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
