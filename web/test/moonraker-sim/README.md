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
**Finish** to advance a print by hand. **Start timer** advances a running
print by one percentage point each second even if you close the tab. The
timer waits during pauses and outages. Finishing, failing or cancelling the
job clears it. A new print always starts in manual mode.

Under **Connection tests**, take a printer offline or drop its next upload
reply after it accepts the file. Check **Last upload** for the name, whether
the job started and whether the simulator dropped the reply. Compare this
with the upload and start counts before choosing **Reconcile** in Farm.
The simulator keeps only metadata and never runs G-code. Use disposable test
files only.

`web/test/moonraker-sim/lab.sh stop` stops all five listeners and discards
the temporary workshop, including its sign-in file. Starting again creates a
fresh workshop. No real printers, saved profiles or LAN announcements are
needed. The lab runs the ordinary Next application. Keep its connections
pointed at the three local endpoints.

To rehearse alongside an open lab, use `lab.sh start practice` with the same
`PP_BINARY`. This creates an independent workshop at `http://127.0.0.3:17138/#farm`
with controls on `127.0.0.1:17134` and printer ports 17135 through 17137. It has
its own password and session. Use `lab.sh stop practice` to discard only that
workshop. The launchers never start a job.

For just the three printers and controls, run `node web/test/moonraker-sim/farm.mjs`
and stop with Ctrl+C. The lab returns the upload receipt directly and honors
the multipart `print=true` flag. The daily-loop harness below keeps its
`result` envelope.

## Mixed farm

Run `PP_BINARY=/path/to/printpartner-next web/test/moonraker-sim/lab.sh start mixed`
with OpenSSL on the path. This opens a third disposable workshop on the same
computer. Sign in at [Farm](http://127.0.0.4:17148/#farm) and open the
[mixed controls](http://127.0.0.1:17144/). The password file is private to your
Linux account. Use `lab.sh stop mixed` to discard only this session.

| Profile | Interface | Exercise |
| --- | --- | --- |
| Sim Aspen | Moonraker on 17145 | Queue an inert file or drop one upload reply. |
| Sim CORE One | PrusaLink on 17146 | Pause, resume or omit job details before finishing. Refresh in Farm. Restore details to review the completed print. |
| Sim H2D | MQTT over TLS on 17147 | Resume, simulate spaghetti and omit HMS. Clear the warning, then restore HMS to see the recovery. Check the client publish count stays zero. |

The Prusa fixture accepts an API key and never overwrites a file. The H2D
fixture answers one report subscription per connection. It rejects publishes.
Its certificate lasts 30 days. Both fixtures generate fresh credentials on
startup. The panel controls synthetic readings only. This exercises driver
behavior after pairing. It does not simulate discovery or a physical print.

Run `node --test web/test/moonraker-sim/*.test.mjs` for the protocol checks.
With the same browser prerequisites as the recovery test, use
`web/test/moonraker-sim/verify-recovery.sh --mixed` for the two isolated
browser runs. Both use a new network namespace with only loopback.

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

## Repeat the recovery tests

On Linux, set `PP_BINARY` to the Next executable, `PP_CHROME` to Chromium
and `NODE_PATH` to the directory containing Playwright. From the repository
root, run `web/test/moonraker-sim/verify-recovery.sh` with bubblewrap installed.
Set `PP_EVIDENCE` to a writable directory to save screenshots.

Each run creates a temporary workshop and a private network. The browser
registers a printer, queues a comment-only file, confirms the simulated bed
is clear and holds to start. The simulator accepts the file and drops the
reply. The test restarts Next while the job runs, checks that a duplicate
send fails, then records that the printer received the file.

- After a successful print, only inspecting the linked copy changes the
  verified count. A second restart must preserve the inspection.
- After a failed print, the copy starts unchecked. Requeue creates a new
  upload-only job. Restarting or cancelling the dialog must send nothing.
  Confirming the new upload must leave the start count at one.
