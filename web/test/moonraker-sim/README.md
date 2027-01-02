# Moonraker simulator

## Try three printers in Print Partner Next

On Linux with a systemd user session and Node.js 24 or newer, run the
following from the repository root. Supply the compiled Next executable.

```sh
PP_BINARY=/path/to/printpartner-next web/test/moonraker-sim/lab.sh start
```

Open [Farm](http://127.0.0.2:17128/#farm) on the same computer. The launcher
prints the path of the temporary password file. Sign in, then open the
[control panel](http://127.0.0.1:17124/) in another tab. The launcher registers
all three profiles directly. LAN discovery skips loopback.

| Printer | Moonraker endpoint | Initial status |
| --- | --- | --- |
| Sim Aspen | `http://127.0.0.1:17125` | Standby |
| Sim Birch | `http://127.0.0.1:17126` | Printing at 38% |
| Sim Cedar | `http://127.0.0.1:17127` | Paused at 64% |

Press **Resume** on Cedar and **Refresh** on its Farm card. Use **+10%** or
**Finish** to advance a print. **Connection tests** can take a printer offline
or drop the next upload reply after accepting it. Check the counters before
reconciling an uncertain result. Each printer keeps only upload metadata.
The simulator never runs G-code. Use disposable test files only.

`web/test/moonraker-sim/lab.sh stop` stops all five listeners and discards
the temporary workshop, including its sign-in file. Starting again creates a
fresh workshop. No real printers, saved profiles or LAN announcements are
needed. The lab runs the ordinary Next application. Keep its connections
pointed at the three local endpoints.

For just the three printers and controls, run `node web/test/moonraker-sim/farm.mjs`
and stop with Ctrl+C. The lab returns the upload receipt directly and honors
the multipart `print=true` flag. The daily-loop harness below keeps its
`result` envelope.

## Single printer for the daily-loop test

`moonraker-sim.mjs` is a stateful Moonraker printer for the daily-loop test
(GRE-1528). It uses only Node's standard library. It answers the Moonraker
paths Print Partner calls and keeps its own printer state, so a print start only
changes that state. It never opens a connection of its own, and no real printer
or print is involved.

```sh
node web/test/moonraker-sim/moonraker-sim.mjs --api-key-file <file> \
  [--host 127.0.0.1] [--port 0] [--control-host 127.0.0.1] [--control-port 0]
```

The first line on stdout is `{"printer_port":N,"control_port":N}`. SIGTERM or
SIGINT stops it. The API key is read from the file and is never printed or
logged. Without `--api-key-file`, every request is accepted. With it, a request
without the matching `X-Api-Key` gets 401.

## Printer port

| Request | Answer |
| --- | --- |
| `GET /server/info` | `klippy_state: ready` |
| `GET /printer/info` | Simulated hostname and Klipper version |
| `GET /printer/objects/query?...` | `print_stats`, `virtual_sdcard`, `display_status`, `extruder` and `heater_bed` for the current state |
| `POST /server/files/upload` (multipart, part `file`) | 201 with `result.item` and `result.print_started`. The simulator keeps the name, size and SHA-256 and discards the bytes. A start on a busy printer returns 409. |
| `POST /printer/print/start?filename=` | Starts a file it holds, only from `standby`, `complete` or `cancelled`: state `printing`, progress 0. Otherwise 400. |
| `GET /server/files/list`, `/server/files/directory`, `/machine/proc_stats`, `/server/webcams/list` | Minimal valid answers; the file list shows uploaded names |

States: `standby`, `printing`, `paused`, `complete`, `cancelled`, `error`, and
`offline`, which closes every printer connection without answering, including
one kept alive from before.

## Control port

For the harness only. Run it on host loopback, or publish it only there.

| Request | What it does |
| --- | --- |
| `GET /_sim/log` | State, progress, file name, counts (`requests`, `unauthorized`, `uploads`, `starts`), files by name with size, SHA-256 and upload count, the armed fault, and the last 1,000 requests as method and path. No contents, headers or key. |
| `POST /_sim/state` `{state, progress?, filename?}` | Sets the state. `progress` is 0 to 1. |
| `POST /_sim/fault` `{fault, path?, ms?}` | Arms one fault for the next matching request: `lose-upload` (stores the file, then closes without answering), `lose-start` (starts, then closes), `late` (answers after `ms`, default 70,000), `error-500` (answers 500 and changes nothing). `path` limits `late` and `error-500` to one path. |

## In the daily-loop test

`npm --prefix web run test:daily-loop` starts it beside the Rust-only container
(`web/test/daily-loop/simulator.mjs`): a second container on the run's own Docker
network, named `pp-sim` there, with a new API key file for each run. The product
container reaches it at `http://pp-sim:7125`. Only the control port is published,
on `127.0.0.1`. See [CI, Daily loop](../../../docs/development/ci.md#daily-loop).

## Tests

`npm --prefix web run test:moonraker-sim` runs its tests. They are part of
`npm --prefix web test`.
