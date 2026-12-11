# GRE-822: route browser job state through snapshots

> **Retired gates:** RET-04 removed the `desktop_rebuild` Cargo feature and the `PP_DESKTOP_REBUILD` switch (GRE-2204, GRE-2209, GRE-2219). This page records the slice as it shipped. Every `desktop_rebuild` or `PP_DESKTOP_REBUILD` condition below now always holds, and the flag-off behavior it describes no longer exists.

> GRE-1115 deleted `web/apps/server`, `web/apps/web` and the `@print-partner/server`, `web`, `contracts` and `domain` workspaces. The paths and Node commands on this page refer to them; they exist only in a checkout of `4acbe1a9` ([History](history/README.md)).

`JobProvider` reads `/health` through `useHealthQuery`. When that response
includes `tenant_feature_toggles`, the stored `PP_DESKTOP_REBUILD` value is
exactly `1` or `true`, and the job row follows the socket. A dropped socket
stays on the same subscription. The next frame, including the snapshot after
reconnect, replaces `status`, `message`, and `progress`. HTTP polling does not
run, so a slower read cannot overwrite that frame. `Job not found` still ends
the row.

Without that capability, including while health is still loading, the provider
keeps the existing socket plus HTTP poll. A socket error still leaves the poll
to finish the job. Plan failed-save intent stays with GRE-624. Production
gateway cutover stays with GRE-593.

A lost session during a rebuild job ends the row. `Session expired` and
`Session revoked` call `notifyEngineUnauthorized`. That close handling is
GRE-1001 (`docs/gre-1001-job-session.md`).

```sh
npm run test -w @print-partner/web -- src/context/JobContext.test.tsx
```

That command runs the existing `JobContext` tests plus
`job_context_rebuild_reconnect_uses_snapshot` and
`job_context_flag_off_uses_existing_transport`.
