# Plan autosave

## Runtime ownership

Two different operations exist, and each path has one meaning in every runtime:

- `POST /plans/:id/save` is Node's publishing Save, described in the rest of this page. Only the old UI sent it; that UI was deleted in GRE-1115. It stays on Node with its publishing semantics until Node is removed. No Rust router serves `/plans/:id/save` with the flag on or off, so Node remains the only writer of that operation.
- `POST /plans/{id}/drafts/save` is the Rust draft-only autosave (GRE-418). Node has no route at that path. It writes Plan choices into a working draft and never publishes: Accept (`POST /plans/{id}/drafts/{draft_id}/apply`) is the only path that writes an Accepted Plan.

The replacement UI (`web/apps/ui`, UI slice 6, GRE-1120) never calls `/plans/:id/save`. Its Plan tab saves Part edits (Included and quantity) to the draft through `POST /api/v2/plans/{id}/drafts/save` and header edits (name, order number, customer and due date) through `PUT /api/v2/plans/{id}/drafts/header`. It changes the Build only through Accept. The Rust-only image serves that UI. Making the Rust routes the default for every start is the gateway cutover (GRE-593).

### Rust draft-only autosave

The body is `SavePlanChoicesRequest`, the same shape Node's Save takes: `expected_base`, `expected_draft` (the open draft the browser observed, or `null`), `remap_checkoff_links` and the final `decisions`. The `Idempotency-Key` header is required, trimmed, and 1 to 160 characters; without it the route answers 400 `invalid_request` before reading the body.

`WorkingDraftClient::autosave` runs one immediate SQLite transaction:

1. It reads the receipt for the key first. A replay with the same payload returns the stored receipt and the draft's current workspace and writes nothing. A reused key with a different payload is 409 `idempotency_conflict`. Both happen before the stale-base check.
2. It checks the Accepted base and the observed draft. A stale base is 409 `base_changed`; an observed draft that is no longer open with the same snapshot digest, or a `null` observation while a draft is open, is 409 `draft_changed`.
3. It applies the final choices to the observed draft, or creates a final-state draft when none is open, then runs one Required-unit reconciliation. That reconciliation row is the durable receipt: it stores the key and a digest of the payload.
4. It appends `plan.draft_changed` for each draft write, then commits.

Any failure rolls every write back, including the draft creation. Draft and Part IDs stay as they were; autosave never closes or abandons the observed draft and never writes `plan_revisions`, `plan_apply_requests` or `build_profiles`.

200 is `{ receipt, workspace }`, where `receipt` is `{ profile_id, draft_id, reconciliation_id, snapshot_digest, saved_at }` and `workspace` is the draft workspace read after the commit, so it is never older than the receipt. Refusals use Node's codes: 404 `profile_not_found`; 409 `accepted_baseline_required`, `base_changed`, `draft_changed`, `inputs_changed` and `idempotency_conflict`; 422 `build_archived`, `part_not_found`, `part_ambiguous`, `no_layers` and `no_stls`; Required-unit refusals as a Part edit answers them. Writer contention is 503 `transaction_unavailable` and any other storage failure is 500 `Plan draft update failed`.

```sh
cargo nextest run --locked --manifest-path rust/Cargo.toml --no-tests=fail -p pp-storage -p pp-api -E 'test(ticket_t_61_autosave)'
```

### Rapid edits in the replacement UI

The Plan tab runs Part and header writes one at a time per Build (`useDraftWrites` in `web/apps/ui/src/builds/BuildPlan.tsx`). Each write builds its body when it starts, from the draft the previous answer or refetch left, and each Part decision names the Part by `part_key`, `relative_path` and `source_layer`, never by a draft row ID.

- A lost reply is resent with the same key and the same body. If the first send committed, the core replays its receipt and the edit is kept once.
- Writes never wait for the browser's network, nor for a hidden window to come back. A write that cannot reach the core fails after its retries, and only a new press sends it again.
- After each write the tab reads the Plan, with one try of at most 15 seconds that no other refresh joins or ends, before the next write starts. That one names what the read found, unless the Plan it is for is gone or its own field changed (below).
- When a write is refused or gets no answer, the writes that were queued behind it are not sent. The status line gives the reason of the first and names them all. Enter in a field sends its value again.
- When that read fails, the tab does not know what the Plan holds. Queued writes are not sent, and the fields are read-only until a read that began later answers. The tab reads again by itself, every 5 seconds once the first retries have failed, and after a second it says why the fields are read-only. What the user had typed and then leaves is named as not saved. Once a read answers, an edit that it holds is no longer listed.
- A refused checkbox shows the saved value.
- A blur sends a field only when the user typed in it since its last write. Enter also sends one whose last write failed. Both send only when the typed value differs from the value the field will hold without it: the latest unsettled write's value for that field, or else the saved value. Typing a field back to that value sends nothing for it. A header write carries only the fields it sends; the other header fields come from the header saved when the write starts, so a queued write never resends an older value of a field it did not type.
- A typed field (a quantity or a header field) whose write fails, refused or never confirmed, keeps its typed value, even when another window saved a different value to the same field. Passing through the field sends nothing. Enter, or typing in it and leaving it, sends it again with a new key against the newer draft, and that send replaces the other window's value for that field. A quantity goes with its Part row when another draft takes the place of its own; the tab then lists it as unsaved. A header field that a later write also carries is not restored by the earlier write's failure.
- A queued write is not sent when another draft took the place of the one its value was typed in, or when another window changed its field since. It then fails as `draft_changed`. A value typed while no draft was open is for that accepted Plan, or for the draft that this window started from it. It is not sent once another window has accepted a newer Plan, or has discarded that draft, also when the user leaves the field only after that.
- A field's value counts as this window's while its write is on its way, until a read shows another version without it. That is the version the core checks the write against: the draft and its Parts for a Part write, and the draft header too for a header write. Another window has replaced the value then, even if that window sets the same one again later, so a write that waits is not sent over it. A read shows this if it began after the last write that had an outcome, even when it began before this one was sent.
- The status line names each field that was not saved, also when it is only one and while a later write runs. Signed out, it asks to sign in instead.
- While a field shows text that was typed or sent, its next write counts as made from what the field showed before that text. The header fields take a newer saved header only when no write is queued or running, and a quantity takes a newer saved quantity only when no quantity write for its Part is; a write of the Part's checkbox does not hold it back. Until then a write counts as made from the value they last took, or from this window's own later one once the core has saved that. So a value that another window saved meanwhile is not replaced, even when it is the one from before this window's save.
- What the user was typing in a draft when its Accept landed goes to the next draft only when this window started that draft. Another window's draft can differ from the accepted Plan in ways this tab does not show, such as newer Sources.
- Once a write settles, every field not typed since takes the saved draft when the refetch lands, including a value another window saved after a confirmed write, even when that value equals the one the field showed before. A blur without typing then sends nothing.
- No failure abandons, recomputes or accepts the draft.

The `GRE-1183 rapid Plan edits stay draft-only through every failure` tests in `web/apps/ui/src/builds/Plan.test.tsx` cover three Part edits before the first reply (a committed-but-lost reply, a refusal after another window's save, and a later resend), another window saving the same quantity or header field first (the field keeps the typed value), another window saving it just after a confirmed save, including restoring the earlier value (the field shows the saved value and sends nothing), a queued Customer edit refused after another window renamed the Build (the retry sends Customer over the newer name), a Customer typed back to its saved value while Name saves (nothing is sent for it), and a queued write after a refusal whose refetch fails (it is not sent). `web/apps/ui/src/builds/PlanSaves.test.tsx` covers a browser without a network, a core that is away, a Plan that cannot be read after a save, and another window that accepts or discards the draft meanwhile:

```sh
npm --prefix web run test -w @print-partner/ui -- src/builds/Plan.test.tsx src/builds/PlanSaves.test.tsx
```

## Node publishing Save

Ordinary file and quantity edits use one `POST /plans/:id/save` request. The browser sends stable file identities, final choices, the accepted Plan base, and the exact open draft it observed, or null. It keeps newer local choices visible while the request runs.

The server owns the complete save. It prepares a command-owned draft with the final choices, reconciles Required units once, and publishes through the existing native `applyPlanChanges` operation. It does not update accepted revisions in place. The SQLite transaction rolls back draft creation, reconciliation, publication and lifecycle changes together on failure.

A retry sends the same original command and idempotency key. The browser retains that failed ordinary-Save request (payload and identity) until a deliberate retry succeeds or the user discards pending edits; it does not invent a new key for the same failed intent. Retention is per Plan: switching Builds keeps each Plan's failed intent without applying it to another Plan or automatically resending it. Navigation and ordinary `preparePlan` leave a definitive rejection in place; only deliberate `retryPlanSave` (Retry save) resends it. A definitive rejection stays available for deliberate Retry until a successful prepare with applyManifest consumes it; that applyManifest prepare continues without replaying the rejected payload so later plain prepares do not stick it. The server checks the durable receipt before testing the current Plan base. A reused key with a different payload fails. Existing draft work is copied rather than abandoned before success; only the explicitly selected original draft closes after publication succeeds.

The response contains the commit receipt, a full authoritative Review, the profile summary, and closed draft IDs. The server captures the Review snapshot and profile summary together before asynchronous filament enrichment. A receipt may refer to an earlier commit on replay, but the returned Review must not predate that receipt.

The browser hydrates both Review variants from this result, retains newer local intent, and rejects older responses. It invalidates other screens without fetching every screen before reporting Saved. Source recovery and explicit draft operations retain their existing APIs and safety rules.

## Design decision

Two designs were compared: composing the native draft/publication operations, and directly applying accepted-plan deltas. Native composition is the base because it retains the existing history, completion, production and Checkoff protections. The delta design contributed applying choices in memory before the first draft insertion and capturing one consistent read snapshot.

Direct accepted-row mutation was rejected because it bypasses immutable revision and Required-unit ownership rules. Blindly chaining the old endpoints was rejected because it reconciles twice and ordinary recompute abandons open drafts. The independent design check agreed with native composition plus final-state insertion and consistent response capture.

## Verification

### Typed quantities

Grid, table, and mobile quantity controls share the same editor. Typing stays local until Enter or blur; the plus and minus buttons step from the typed value. Escape cancels unfinished typing. Empty values, fractions, and numbers outside the existing 1–10,000 limit do not save and show an inline error. An incoming save result does not replace an unfinished entry.

The browser check for these controls (`scripts/check-plan-quantities.mjs`) drove the old UI and was removed with it in GRE-1115.

### Save integrity and latency

Real SQLite tests cover atomic rollback, existing draft preservation, progress, source changes, committed retries, changed payloads and stale bases. Route tests require one reconciliation and confirmed state. Client tests delay responses and exercise rapid choices, retry identity, cache hydration and Build navigation.

Latency is measured from the click to confirmed Saved, separately from immediate checkbox feedback. The target is at least 95 percent of repeated single-file and folder saves below two seconds, without reversals or lost persistence. Local tests and live-host measurements are reported separately; a passing local benchmark is not proof of deployed latency.

Run the repeatable server benchmark from `web/`:

```sh
node --conditions=development --import tsx scripts/plan-save-benchmark.mts
```

It creates an isolated temporary database with 350 initially selected files across seven tracked sources, compares 30 single-file and 30 ten-file saves per path, checks returned choices, and fails if the new path's 95th percentile exceeds two seconds. Add `--serve` to start that fixture on loopback port 5182 for browser testing. It does not use the production database.

The September 6 local run measured new-path p95 server times of 385 ms for single files and 279 ms for ten-file batches, compared with 660 ms and 485 ms for the old sequence. These are local server timings, not network or browser timings.

An isolated development-browser pass observed 19 of 20 single-file/folder saves below 0.9 seconds; one single-file sample took 3.45 seconds. Timings include browser-control and polling overhead. No checkbox reversals or error alerts occurred, and three quick reversals retained the final selection. Live-host latency still needs measurement after deployment.

## Database statement reuse

Live verification after PR55 measured nine click-to-Saved samples at 1.54 to 2.44 seconds, with no observed checkbox reversals. Only four were below two seconds. Eight supplied server timing records showed the save command averaging 1209 ms and accepted snapshot/summary reads averaging 251 ms. Filament lookup averaged less than one millisecond. The two-second live target was not met.

To profile the save endpoint against the isolated fixture, excluding the old multi-request path:

```sh
node --conditions=development --import tsx scripts/plan-save-benchmark.mts --single-request-only --profile
```

The command prints the path to a `save.cpuprofile` file. Profiling starts after fixture setup and captures 30 single-file and 30 ten-file saves. Import the file into a JavaScript CPU profiler to inspect the call tree.

The local profile identified repeated SQL construction and statement compilation in the per-part and per-unit insert loops. The save now prepares each repeated insert once within its operation and reuses it for each row. Row order, returned identities, transaction boundaries, reconciliation, native Apply and verification remain unchanged. Nullable geometry booleans bind explicit SQL values so unknown geometry stays `NULL`, distinct from `false`.

With profiling enabled in both runs, single-file p95 fell from 235 to 164 ms and ten-file p95 from 237 to 164 ms. Sampled time inside `savePlanChoices` fell from 8.80 to 4.34 seconds across the 60 saves. These are local measurements; deployment and live click-to-Saved acceptance must still be verified. A real SQLite regression checks that the seven repeated insert statements are prepared once per save rather than once per part or unit, while existing tests retain rollback, retry, source-change and completed-progress coverage.
