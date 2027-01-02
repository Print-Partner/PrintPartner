// A single report per authenticated subscription, matching the Next status reader.
// There is no command handler, broker forwarding or outbound connection.
import { execFileSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createServer } from "node:tls";

const serial = "SIM_H2D";
const topic = Buffer.from(`device/${serial}/report`);
const states = {
  standby: "IDLE",
  printing: "RUNNING",
  paused: "PAUSE",
  complete: "FINISH",
  error: "FAILED",
  cancelled: "FAILED",
};

function certificates() {
  const cwd = mkdtempSync(join(tmpdir(), "pp-h2d-"));
  const openssl = (...args) => execFileSync("openssl", args, { cwd, stdio: "ignore" });
  try {
    const req = ["req", "-new", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes"];
    openssl(
      ...req,
      "-x509",
      "-days",
      "30",
      "-subj",
      "/CN=Disposable lab CA",
      "-addext",
      "basicConstraints=critical,CA:TRUE",
      "-keyout",
      "ca.key",
      "-out",
      "ca.pem",
    );
    openssl(...req, "-subj", "/CN=Sim H2D", "-keyout", "server.key", "-out", "server.csr");
    writeFileSync(
      join(cwd, "ext"),
      "basicConstraints=critical,CA:FALSE\nsubjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n",
    );
    openssl(
      "x509",
      "-req",
      "-in",
      "server.csr",
      "-days",
      "30",
      "-CA",
      "ca.pem",
      "-CAkey",
      "ca.key",
      "-set_serial",
      "2",
      "-extfile",
      "ext",
      "-out",
      "server.pem",
    );
    const read = (name) => readFileSync(join(cwd, name), "utf8");
    return { key: read("server.key"), cert: read("server.pem"), certificate: read("ca.pem") };
  } finally {
    rmSync(cwd, { recursive: true, force: true });
  }
}

function report(p) {
  const print = {
    gcode_state: states[p.state],
    mc_percent: Math.round(p.progress * 100),
    subtask_name: p.filename,
    ams: {
      ams: [
        {
          id: "0",
          tray: [
            { id: "0", tray_type: "PLA", tray_color: "4566CCFF" },
            { id: "1", tray_type: "PETG", tray_color: "EFAD19FF" },
          ],
        },
      ],
    },
    print_error: 0,
  };
  if (!p.omitHms) print.hms = p.alert ? [{ code: "0300-8003" }] : [];
  const body = Buffer.concat([Buffer.from([0, topic.length]), topic, Buffer.from(JSON.stringify({ print }))]);
  const header = [0x30];
  for (let size = body.length; size; size >>>= 7) header.push((size & 127) | (size > 127 ? 128 : 0));
  return Buffer.concat([Buffer.from(header), body]);
}

// MQTT 3.1.1 frames can span TLS records or arrive together. This fixture only
// accepts short CONNECT and SUBSCRIBE packets. Disconnect on any other request.
async function* frames(socket) {
  let buf = Buffer.alloc(0);
  for await (const chunk of socket) {
    buf = Buffer.concat([buf, chunk]);
    while (buf.length >= 2) {
      const header = buf[1] < 128 ? 2 : 3;
      if (buf.length < header) break;
      const size = header === 2 ? buf[1] : (buf[1] & 127) + 128 * buf[2];
      if (size > 4096) return;
      if (buf.length < header + size) break;
      yield [buf[0], buf.subarray(header, header + size)];
      buf = buf.subarray(header + size);
    }
  }
}

function validConnect(body, secret) {
  if (body.length < 12 || !body.subarray(0, 8).equals(Buffer.from([0, 4, 77, 81, 84, 84, 4, 0xc2]))) return false;
  let offset = 10;
  const field = () => {
    if (offset + 2 > body.length) return null;
    const size = body.readUInt16BE(offset);
    offset += 2 + size;
    return offset <= body.length ? body.subarray(offset - size, offset).toString() : null;
  };
  return !!field() && field() === "bblp" && field() === secret && offset === body.length;
}

async function serve(socket, p, secret) {
  let connected = false,
    subscribed = false;
  for await (const [type, body] of frames(socket)) {
    if (p.state === "offline") return;
    if (type >> 4 === 3) {
      p.counts.publishes++;
      return;
    }
    if (!connected && type === 0x10 && validConnect(body, secret)) {
      socket.write(Buffer.from([32, 2, 0, 0]));
      connected = true;
    } else if (
      connected &&
      !subscribed &&
      type === 0x82 &&
      body.length === topic.length + 5 &&
      body.readUInt16BE(0) &&
      body.readUInt16BE(2) === topic.length &&
      body.subarray(4, -1).equals(topic) &&
      body.at(-1) === 0
    ) {
      p.counts.subscriptions++;
      subscribed = true;
      socket.write(Buffer.concat([Buffer.from([144, 3, body[0], body[1], 0]), report(p)]));
    } else return;
  }
}

export async function startH2D(port) {
  const { certificate, key, cert } = certificates();
  const secret = randomBytes(18).toString("base64url");
  const printer = { counts: { publishes: 0, subscriptions: 0 }, state: "standby", omitHms: false, alert: false };
  const sockets = new Set();
  const server = createServer({ key, cert, handshakeTimeout: 3000 }, (socket) => {
    socket.setTimeout(5000, () => socket.destroy());
    serve(socket, printer, secret).then(
      () => socket.destroy(),
      () => socket.destroy(),
    );
  });
  server.on("connection", (socket) => {
    if (printer.state === "offline") return socket.destroy();
    sockets.add(socket);
    socket.once("close", () => sockets.delete(socket));
  });
  server.listen(port, "127.0.0.1");
  await once(server, "listening");
  return {
    printer,
    printerPort: server.address().port,
    credentials: { serial, secret, certificate },
    close() {
      for (const socket of sockets) socket.destroy();
      return new Promise((resolve) => server.close(resolve));
    },
  };
}
