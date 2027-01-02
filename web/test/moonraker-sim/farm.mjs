// Local test equipment only. All printer requests terminate inside this process.
import { once } from "node:events";
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import { pathToFileURL } from "node:url";
import { startPrinter } from "./moonraker-sim.mjs";

const host = "127.0.0.1";
const panel = readFileSync(new URL("farm.html", import.meta.url));
const profiles = [
  { name: "Sim Aspen", size: 250, nozzle: 0.4, state: "standby", progress: 0, filename: null },
  { name: "Sim Birch", size: 300, nozzle: 0.4, state: "printing", progress: 0.38, filename: "Gantry corner.gcode" },
  { name: "Sim Cedar", size: 350, nozzle: 0.6, state: "paused", progress: 0.64, filename: "Cable saddle.gcode" },
];

function machine(sim, profile) {
  const { printer: p, printerPort } = sim;
  const { name, size, nozzle, state, progress, filename } = profile;
  const endpoint = `http://${host}:${printerPort}`;
  Object.assign(p, { state, progress, filename });
  let beforeOutage, timer;
  function stopTimer() {
    clearInterval(timer);
    timer = undefined;
  }
  function advance(points) {
    p.progress = Math.min(100, Math.round(p.progress * 100) + points) / 100;
    if (p.progress === 1) {
      stopTimer();
      p.state = "complete";
    }
  }
  function startTimer() {
    timer = setInterval(() => {
      if (p.state === "printing") advance(1);
    }, 1000);
  }
  function controls() {
    if (p.state === "offline") return { reconnect: () => (p.state = beforeOutage) };
    const actions = {};
    if (p.state === "printing" || p.state === "paused") {
      if (p.state === "printing") {
        actions.pause = () => (p.state = "paused");
        actions.advance = () => advance(10);
        if (timer === undefined) actions.time = startTimer;
      } else actions.resume = () => (p.state = "printing");
      if (timer !== undefined) actions.manual = stopTimer;
      actions.finish = () => advance(100);
      actions.fail = () => (p.state = "error");
      actions.cancel = () => (p.state = "cancelled");
    } else if (p.state === "standby") {
      actions.sample = () => Object.assign(p, { state: "printing", progress: 0, filename: "Motor mount.gcode" });
    } else {
      actions.clear = () => Object.assign(p, { state: "standby", progress: 0, filename: null });
    }
    actions.offline = () => {
      beforeOutage = p.state;
      p.state = "offline";
    };
    if (p.fault) actions.disarm = () => (p.fault = null);
    else actions.drop = () => (p.fault = { kind: "lose-upload" });
    return actions;
  }

  return {
    stopTimer,
    snapshot: () => ({
      name,
      size,
      nozzle,
      endpoint,
      state: p.state,
      progress: p.progress,
      filename: p.filename,
      timed: timer !== undefined,
      lastUpload: p.lastUpload,
      uploads: p.counts.uploads,
      starts: p.counts.starts,
      armed: !!p.fault,
      actions: Object.keys(controls()),
    }),
    act(action) {
      const available = controls();
      if (!Object.hasOwn(available, action)) return false;
      available[action]();
      if (p.state === "cancelled" || p.state === "error") stopTimer();
      return true;
    },
  };
}

export async function startFarm(port = 17124) {
  const servers = [];
  const machines = [];
  const snapshot = () => machines.map((m) => m.snapshot());
  const dashboard = createServer((req, res) => {
    const origin = `http://${host}:${req.socket.localPort}`;
    res.setHeader("Cache-Control", "no-store");
    res.setHeader(
      "Content-Security-Policy",
      "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
    );
    res.setHeader("X-Content-Type-Options", "nosniff");
    const reply = (status, body) => {
      res.writeHead(status, { "content-type": "application/json" });
      res.end(JSON.stringify(body));
    };
    if (`http://${req.headers.host}` !== origin || (req.headers.origin && req.headers.origin !== origin))
      return reply(403, "Local only");
    if (req.method === "GET" && req.url === "/") {
      res.writeHead(200, { "content-type": "text/html; charset=utf-8" });
      return res.end(panel);
    }
    if (req.headers["x-pp-simulator"] !== "1") return reply(403, "Use the control panel");
    if (req.method === "GET" && req.url === "/api/printers") return reply(200, snapshot());
    const route = /^\/api\/printers\/(\d)\/([a-z]+)$/.exec(req.url);
    if (req.method !== "POST" || !route || !machines[route[1]]) return reply(404, "Unknown control");
    if (!machines[route[1]].act(route[2])) return reply(409, "State changed. Check the printer and try again.");
    reply(200, snapshot());
  });
  const close = async () => {
    for (const m of machines) m.stopTimer();
    if (dashboard.listening) {
      dashboard.close();
      dashboard.closeAllConnections();
    }
    await Promise.all(servers.map((s) => s.close()));
  };
  try {
    for (const profile of profiles) {
      const sim = await startPrinter({
        port: port ? port + servers.length + 1 : 0,
        hostname: profile.name.toLowerCase().replace(" ", "-"),
        nozzle: profile.nozzle,
        lab: true,
        maxUpload: 64 * 1024 * 1024,
      });
      servers.push(sim);
      machines.push(machine(sim, profile));
    }
    dashboard.listen(port, host);
    await once(dashboard, "listening");
    const url = `http://${host}:${dashboard.address().port}`;
    return { url, snapshot, close };
  } catch (error) {
    await close();
    throw error;
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const farm = await startFarm();
  console.log("Moonraker test controls", farm.url);
  for (const p of farm.snapshot()) console.log(p.name, p.endpoint);
  for (const signal of ["SIGINT", "SIGTERM"]) process.once(signal, farm.close);
}
