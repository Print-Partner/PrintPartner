import assert from "node:assert/strict";
import { once } from "node:events";
import { test } from "node:test";
import { connect } from "node:tls";
import { startFarm } from "./farm.mjs";

async function lab(t) {
  const farm = await startFarm(0, { mixed: true });
  t.after(() => farm.close());
  return farm;
}

test("mixed dashboard only exposes readings and simulated controls", async (t) => {
  const farm = await lab(t);
  const url = farm.url + "/api/printers";
  const headers = { "x-pp-simulator": "1" };
  const list = await (await fetch(url, { headers })).json();
  assert.deepEqual(list, farm.snapshot());
  assert.deepEqual(
    list.map((p) => p.driver),
    ["moonraker", "prusa_link", "bambu"],
  );
  for (const i of [1, 2]) assert.ok(!JSON.stringify(list).includes(farm.credentials(i).secret));
  assert.doesNotMatch(JSON.stringify(list), /CERTIFICATE|PRIVATE KEY/);
  assert.equal((await fetch(url + "/2/drop", { method: "POST", headers })).status, 409);
  assert.equal((await fetch(url + "/1/pause", { method: "POST" })).status, 403);
  assert.deepEqual(list, farm.snapshot());
});

test("PrusaLink requires its key, honors storage only, rejects busy starts and never overwrites", async (t) => {
  const farm = await lab(t);
  const { endpoint } = farm.snapshot()[1];
  const key = { "x-api-key": farm.credentials(1).secret };
  const get = (path) => fetch(endpoint + path, { headers: key });
  const path = "/api/v1/status";
  assert.equal((await fetch(endpoint + path)).status, 401);
  assert.equal((await get("/printer/info")).status, 404);
  const initial = await (await get(path)).json();
  assert.equal(initial.printer.state, "PRINTING");
  const detail = await (await get("/api/v1/job")).json();
  assert.equal(detail.id, initial.job.id);
  assert.equal(detail.file.display_name, "Gantry corner.gcode");
  const put = async (name, flag = "?0") =>
    (
      await fetch(endpoint + "/api/v1/files/usb/" + name, {
        method: "PUT",
        headers: { ...key, "print-after-upload": flag, overwrite: "?0", "content-type": "application/octet-stream" },
        body: "; test content canary\n",
      })
    ).status;
  assert.equal(await put("unsafe%2Fpart.gcode"), 400);
  assert.equal(await put("plate.gcode", "true"), 400);
  assert.equal(await put("plate.gcode", "?1"), 409);
  assert.equal(await put("plate%201.gcode"), 201);
  assert.equal(await put("plate%201.gcode"), 409);
  const p = farm.snapshot()[1];
  assert.equal(p.uploads, 1);
  assert.equal(p.starts, 0);
  assert.equal(p.filename, detail.file.display_name);
  assert.deepEqual(p.lastUpload, { name: "plate 1.gcode", started: false, dropped: false });
  assert.doesNotMatch(JSON.stringify(p), /content canary/);
});

test("H2D accepts a fragmented TLS login and counts but rejects a client publish", async (t) => {
  const farm = await lab(t);
  const h2d = () => farm.snapshot()[2];
  const { certificate, secret } = farm.credentials(2);
  const client = async (password) => {
    const socket = connect({ host: "127.0.0.1", port: Number(new URL(h2d().endpoint).port), ca: certificate });
    await once(socket, "secureConnect");
    const field = (s) => Buffer.concat([Buffer.from([0, s.length]), Buffer.from(s)]);
    const payload = Buffer.concat([
      field("MQTT"),
      Buffer.from([4, 0xc2, 0, 10]),
      field("fixture"),
      field("bblp"),
      field(password),
    ]);
    socket.write(Buffer.from([16, payload.length]));
    socket.write(payload);
    return socket;
  };
  const denied = await client("incorrect");
  let bytes = 0;
  denied.on("data", (data) => (bytes += data.length));
  await once(denied, "close");
  assert.equal(bytes, 0);
  const socket = await client(secret);
  assert.deepEqual((await once(socket, "data"))[0], Buffer.from([32, 2, 0, 0]));
  socket.write(Buffer.from([48, 4, 0, 1, 120, 0]));
  await once(socket, "close");
  assert.equal(h2d().publishes, 1);
  assert.equal(h2d().subscriptions, 0);
  assert.equal(h2d().state, "paused");
  assert.equal(h2d().progress, 0.64);
});
