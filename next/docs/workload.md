# Inspection workload

Test the hypothesis that a warm save for four copies on a 1,024-copy build can avoid transferring unrelated builds and stay below 100 ms at the 95th percentile on the development desktop. Count from calling the bench action through a committed receipt, updated model, rendered counter and two animation frames. Include twelve builds of 32 parts by 32 copies with three accepted revisions each and the welcome example. Use release binaries, embedded assets, one Chromium client and disposable local files. Leave live event listening out of the measured loop to isolate the initiating client.

Discard three warmups in every run. Keep twelve different inspections. Verify the returned version, marks, receipt, progress and actual transferred bytes on every iteration. Kill the host and compare the complete reopened workshop with the last full snapshot. Alternate five or more pairs under an exclusive build slot. Keep the profiling run separate. A trial failure invalidates the comparison. This workload makes no claim about real printer waits, internet transfers or a different computer.

## Version 0.1 result on December 28, 2026

The delivered build met the target. Warm inspection was faster than the earlier full-refresh build of this same new application. Its median visible time was **33.30 ms**, versus 52.67 ms in the reference. A separate CPU profile and browser resource timings put most of the remaining wait in the two requested animation frames. This comparison says nothing about speed relative to the previous Print Partner product or the language studies.

| Measured step | Reference median and run range | Delivered median and run range | Reference p95 | Delivered p95 |
| --- | --- | --- | --- | --- |
| Action through two display frames | 52.67 ms (50.55 to 73.60) | 33.30 ms (33.25 to 33.30) | 78.80 ms | 34.10 ms |
| Same action through DOM update, before frames | 46.67 ms (37.05 to 54.25) | 8.52 ms (8.40 to 12.30) | 61.30 ms | 13.00 ms |
| State response | 15.27 ms (14.90 to 23.05) | 0.98 ms (0.90 to 1.40) | 25.90 ms | 2.20 ms |
| Command response | 4.10 ms (3.95 to 6.35) | 1.68 ms (1.60 to 2.70) | 6.80 ms | 2.80 ms |
| State body | 2,117,540 bytes (constant median) | 178,582 bytes (constant median, rounded) | 2,121,098 bytes | 181,459 bytes |

Each side ran six times, alternating reference and delivery from 1:48:02 to 1:48:34 AM EST. Each median is the median of six run medians. Each p95 is the 69th of 72 sorted retained measurements. All 144 measured inspections and all 36 warmups completed without an unexpected response. Every process reached 60 verified copies and the saved state matched its complete reopened state after SIGKILL. The table uses the executable from the final package, including the 3D plate viewer. Earlier development runs are excluded.

Both were optimized Linux builds with thin LTO, local SQLite, embedded UI, one Chrome for Testing 158.0.8127.18 client and the same workload. The shared host was an AMD Ryzen AI MAX+ 395 with 32 logical CPUs. A reserved fleet slot covered the run. One-minute system load fell from 9.47 to 7.96. GPU utilization was 0% at the start and after each of the first five pairs. The last pair saw 88% and 64% on this shared host. Both runs are included. Other desktop and service processes remained active. No power mode changes were made.

The first version returned all builds and redrew part canvases on every save. The delivered host sends just the affected build and receipt when the client is exactly one change behind on the same host instance and the operation has a known write set. Other clients get a full refresh when needed. The browser reuses model previews. A separate Chromium profile recorded 184 samples in `drawPart` and 104 in `scrollIntoView` on the reference. Neither was in the top twelve on delivery. An approximately 2.1 MB response taking 15.27 ms represents about 139 MB/s including HTTP and JSON work. That is far below local memory throughput. A faster disk alone cannot recover 19.37 ms from a roughly 4 ms command. The 38.15 ms reduction before the frame wait can account for the visible gain. At the observed 16.7 ms frame cadence, two frame boundaries mask most remaining savings.

## Repeat

Use [the workload](../tests/workload.cjs) with Playwright resolvable by Node. Start from the project root after building the release binaries. Pass the executable for each run as `PP_BINARY`. Save the last JSON line of each run. Run the profiling configuration separately. The reference is a retained development binary, not a Git release. No reference executable is needed to check the delivery against its own target.

```sh
PP_BINARY="$PWD/target/release/printpartner-next" node tests/workload.cjs
PP_BINARY="$PWD/target/release/printpartner-next" PP_PROFILE=1 node tests/workload.cjs
```

| Input | SHA-256 |
| --- | --- |
| Reference | `6340667d305f0b7108f459b1f6b47f52584118d53a70f2892f9b7434f0a4fb05` |
| Delivered | `e92966f199bef3898eb10241c47f49a1f585711b3f37f62bec637de0b9bf8a0d` |
| Harness | `b38e873af1575578a39136583b04116dc3175c0439637e3b476827e8ca72d381` |

The timed window includes writes, model refresh, rendering and the frame wait. It excludes fixture creation, user decision time, initial startup, remote provider latency and the final independent recovery check. There is no comparison here for cold startup, very large model import or long-history replay.

## Thumbnails, plan review and exports

The original [daily loop](https://github.com/Print-Partner/PrintPartner/blob/2033d3e5af1e9e8eda14967b0e9eb22c10aa1d94/docs/product/daily-loop.md#speed) also calls out three other slow operations. The [100-copy workload](../tests/daily-workload.cjs) tests whether a pack of repeated pieces can reuse compressed geometry while preserving one ordinary ZIP file entry per physical copy. Compare the release build immediately before that change (`1a314e5fc`) with the packaged build. Both use the same six models, 100 copies, compression method, data validation, profile settings and local browser.

**The STL pack was faster.** The other ranges overlap. This comparison measures one change within the fresh app. It cannot establish parity with the retired Node product.

| Operation | Before median and run range | Delivered median and run range | Before p95 | Delivered p95 |
| --- | --- | --- | --- | --- |
| ZIP of all 100 STL files and manifest | 95.85 ms (95.65 to 96.30) | 10.07 ms (9.90 to 10.60) | 98.70 ms | 11.40 ms |
| HTML checklist | 4.75 ms (4.65 to 4.85) | 4.77 ms (4.70 to 4.80) | 5.60 ms | 5.40 ms |
| Change quantity, preview and accept | 4.78 ms (4.55 to 5.65) | 4.50 ms (4.40 to 4.65) | 7.80 ms | 7.90 ms |
| Draw one 96 px model, app caches cleared | 2.77 ms (2.65 to 3.35) | 2.60 ms (2.50 to 2.70) | 7.30 ms | 6.80 ms |
| Draw again from the preview cache | 0.10 ms (0.10 to 0.10) | 0.10 ms (0.10 to 0.10) | 0.20 ms | 0.20 ms |

Six alternating pairs ran from 1:48:34 to 1:49:10 AM EST on the same host with the same build reservation. Load fell from 7.96 to 5.76. The first GPU reading after a run was 2%, the rest 0%. The same three warmups, twelve measured iterations per process and aggregation rules apply. All 180 iterations including warmups completed. Every process reopened with the same 31 accepted revisions and the same 100 original IDs.

- The thumbnail timer covers the app's mesh fetch when needed and drawing on a real canvas. It excludes frame presentation. The test checks rendered pixels. Clearing the two app caches leaves the operating system and browser caches alone. At 0.1 ms the cached sample is close to the timer resolution.
- The plan timer covers one quantity increase, both writes, the review request and client state refreshes. It excludes typing, autosave delay, human review and painting the editor. A separate decrease restores the prior quantity. The test verifies the exact change and every prior copy ID in both directions.
- Download timing includes host preparation and reading the entire response in the browser. It excludes the save dialog and disk writes on the client. Outside the timer Python opens each ZIP, checks the accepted revision, count and ordered IDs and reads every file to compare its SHA-256 digest to the manifest. Each HTML document has 100 corresponding checkboxes and six embedded PNG images. Both builds sent about 2.14 MB per pack and 21,801 bytes per checklist.

A separate profile read the host process's Linux CPU and physical read counters immediately around 22 retained ZIP requests. The previous implementation consumed 209 ticks of CPU, the new one 17 ticks, at 100 ticks per second. Neither registered physical reads. The original cost came largely from compressing 100 models on one CPU thread. The delivered version compresses six and writes independent entries for all 100. The 9.5-fold reduction in elapsed time is below the 16.7-fold ceiling from the count of compression calls. At about 213 MB/s for the whole loopback response, compression of the six distinct models and moving the result to the browser still take time. A kit with all unique parts has nothing to reuse.

Run the following with Python 3 available, using the same browser setup as the inspection test.

```sh
PP_BINARY="$PWD/target/release/printpartner-next" node tests/daily-workload.cjs
```

| Input | SHA-256 |
| --- | --- |
| Before reusing compressed data | `210b3bf663280587ae3c3b8e0961f26180771a5eba10d3d83f2d36648347076d` |
| Daily workload | `f71cf0508ecb27c903399514b5c4e2e5185cbea95eac5a91aa765328264b9c06` |
