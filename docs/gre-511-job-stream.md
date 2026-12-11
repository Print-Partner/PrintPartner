# GRE-511: no lost or repeated job stream events

`/ws/jobs/{id}` (GRE-799) reads the job snapshot and registers the
subscriber in one storage writer command. The single writer thread runs
that command to the end before it takes the next one. So no commit can land
between the snapshot read and the subscribe. The subscriber also records the
snapshot version and drops any published snapshot at or below it, so a
commit already in the snapshot is not sent again.

`job_ws_subscribe_during_commits_loses_and_repeats_nothing` in
`rust/crates/pp-api/tests/jobs_http.rs` proves this over HTTP. A worker
commits the claim, progress 1 through 12, and the finish. One socket opens
before the claim and must receive 15 distinct frames. After each of the first
13 commits the worker reports it over a channel, and the test opens one more
socket while the worker goes on to the next commit. Each of those sockets must
receive an exact suffix of the 15 frames that starts at or after the commit it
was opened behind, ending in the one `done` frame and close 1000. A socket
opened after the finish receives only the final snapshot, then close 1000.
Reconnect after a
lagged close is `job_ws_reconnect_returns_authoritative_snapshot` (GRE-800).

The verify helper's default `--repo` half of this ticket merged in #278.

```sh
umask 022
export CARGO_TARGET_DIR=/persist/targets/gre-511-job-stream
export CARGO_BUILD_JOBS=2
cargo test -p pp-api --locked --manifest-path rust/Cargo.toml --test jobs_http job_ws_subscribe_during_commits
```

With the feature off, the filter runs 1 test, the 404 stub. With the feature
on, it runs 1 test.
