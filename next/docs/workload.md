# Inspection workload

Test the hypothesis that a warm save for four copies on a 1,024-copy build can avoid transferring unrelated builds and stay below 100 ms at the 95th percentile on the development desktop. Count from calling the bench action through a committed receipt, updated model, rendered counter and two animation frames. Include twelve builds of 32 parts by 32 copies with three accepted revisions each and the welcome example. Use release binaries, embedded assets, one Chromium client and disposable local files. Leave live event listening out of the measured loop to isolate the initiating client.

Discard three warmups in every run. Keep twelve different inspections. Verify the returned version, marks, receipt, progress and actual transferred bytes on every iteration. Kill the host and compare the complete reopened workshop with the last full snapshot. Alternate five or more pairs under an exclusive build slot. Keep the profiling run separate. A trial failure invalidates the comparison. This workload makes no claim about real printer waits, internet transfers or a different computer.

## Result on December 28, 2026

The delivered build met the target. Warm inspection was faster than the earlier full-refresh build of this same new application. Its median visible time was **33.25 ms**, versus 52.50 ms in the reference. A separate CPU profile and browser resource timings put most of the remaining wait in the two requested animation frames. This comparison says nothing about speed relative to the previous Print Partner product or the language studies.

| Measured step | Reference median and run range | Delivered median and run range | Reference p95 | Delivered p95 |
| --- | --- | --- | --- | --- |
| Action through two display frames | 52.50 ms (50.85 to 54.45) | 33.25 ms (33.25 to 33.30) | 71.40 ms | 33.40 ms |
| Same action through DOM update, before frames | 46.52 ms (40.45 to 49.00) | 8.62 ms (8.40 to 8.70) | 51.70 ms | 9.80 ms |
| State response | 15.45 ms (14.55 to 15.95) | 0.93 ms (0.90 to 1.00) | 18.00 ms | 1.20 ms |
| Command response | 4.12 ms (3.85 to 5.10) | 1.70 ms (1.60 to 1.80) | 5.40 ms | 2.10 ms |
| State body | 2,117,540 bytes (constant median) | 178,582 bytes (constant median, rounded) | 2,121,098 bytes | 181,459 bytes |

Each side ran six times, alternating reference and delivery from 1:35:57 to 1:36:29 AM EST. Each median is the median of six run medians. Each p95 is the 69th of 72 sorted retained measurements. All 144 measured inspections and all 36 warmups completed without an unexpected response. Every process reached 60 verified copies and the saved state matched its complete reopened state after SIGKILL. The table uses the executable from the final package, including the 3D plate viewer. Earlier development runs are excluded.

Both were optimized Linux builds with thin LTO, local SQLite, embedded UI, one Chrome for Testing 158.0.8127.18 client and the same workload. The shared host was an AMD Ryzen AI MAX+ 395 with 32 logical CPUs. A reserved fleet slot covered the run. One-minute system load rose from 3.54 to 3.75. GPU utilization was 0% at the start and after each trial. Other desktop and service processes remained active. No power mode changes were made.

The first version returned all builds and redrew part canvases on every save. The delivered host sends just the affected build and receipt when the client is exactly one change behind on the same host instance and the operation has a known write set. Other clients get a full refresh when needed. The browser reuses model previews. A separate Chromium profile recorded 185 samples in `drawPart` and 102 in `scrollIntoView` on the reference. Neither was in the top twelve on delivery. An approximately 2.1 MB response taking 15.45 ms represents about 137 MB/s including HTTP and JSON work. That is far below local memory throughput. A faster disk alone cannot recover 19.25 ms from a roughly 4 ms command. The 37.9 ms reduction before the frame wait can account for the visible gain. At the observed 16.7 ms frame cadence, two frame boundaries mask most remaining savings.

## Repeat

Use [the workload](../tests/workload.cjs) with Playwright resolvable by Node. Start from the project root after building the release binaries. Pass the executable for each run as `PP_BINARY`. Save the last JSON line of each run. Run the profiling configuration separately. The reference is a retained development binary, not a Git release. No reference executable is needed to check the delivery against its own target.

```sh
PP_BINARY="$PWD/target/release/printpartner-next" node tests/workload.cjs
PP_BINARY="$PWD/target/release/printpartner-next" PP_PROFILE=1 node tests/workload.cjs
```

| Input | SHA-256 |
| --- | --- |
| Reference | `6340667d305f0b7108f459b1f6b47f52584118d53a70f2892f9b7434f0a4fb05` |
| Delivered | `cad0f856743bcd97cd5c3ac0e2b22f50702a1e18f0048433d0eca31c99134dca` |
| Harness | `b38e873af1575578a39136583b04116dc3175c0439637e3b476827e8ca72d381` |

The timed window includes writes, model refresh, rendering and the frame wait. It excludes fixture creation, user decision time, initial startup, remote provider latency and the final independent recovery check. There is no comparison here for cold startup, very large model import or long-history replay.
