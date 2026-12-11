// Round-trip tests for @print-partner/rust-client against Rust-serialized
// fixtures. `client.mjs --check` passes the exported document in
// PP_RUST_CLIENT_DOCUMENT; run standalone, the test exports it with cargo.
import process from "node:process";
import assert from "node:assert/strict";
import test from "node:test";
import ts from "typescript";
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { URL } from "node:url";
import { compare, exportDocument, generate, packageSource, verifyIntegrity, writeGenerated } from "./client.mjs";
import * as client from "../../packages/rust-client/src/index.ts";

const { dtoSchemas, routePath, routes } = client;

const document = JSON.parse(readFileSync(process.env.PP_RUST_CLIENT_DOCUMENT ?? exportDocument(), "utf8"));
const requestDtos = new Set(document.routes.map((route) => route.request).filter(Boolean));
const UNSAFE = Number.MAX_SAFE_INTEGER + 1;

/** Every [path, value] in a JSON value, objects and leaves alike. */
function* nodes(value, path = []) {
  yield [path, value];
  if (value && typeof value === "object") for (const [key, child] of Object.entries(value)) yield* nodes(child, [...path, key]);
}
function replaced(value, path, next) {
  if (path.length === 0) return next(value);
  const copy = Array.isArray(value) ? [...value] : { ...value };
  const result = replaced(value[path[0]], path.slice(1), next);
  if (result === undefined) delete copy[path[0]];
  else copy[path[0]] = result;
  return copy;
}
/** At path: whether the generated schema allows any JSON there (z.json()), whether the node is a record, and whether it is a record entry. */
function shapeAt(schema, value, path) {
  let [current, entry] = [schema, false];
  const settle = () => {
    for (let def = current._zod.def; ["nullable", "optional", "union"].includes(def.type); def = current._zod.def) {
      current = def.type === "union" ? def.options.find((option) => option.safeParse(value).success) ?? def.options[0] : def.innerType;
    }
  };
  for (const key of path) {
    settle();
    const def = current._zod.def;
    if (def.type === "lazy") return { json: true, record: false, entry };
    [current, entry] = def.type === "object" ? [def.shape[key], false] : def.type === "array" ? [def.element, false] : [def.valueType, true];
    value = value?.[key];
  }
  settle();
  return { json: current._zod.def.type === "lazy", record: current._zod.def.type === "record", entry };
}
const wrongType = (value) => (value === null ? false : typeof value === "string" ? 1 : typeof value === "number" ? String(value) : typeof value === "boolean" ? "true" : Array.isArray(value) ? {} : []);

test("the package is the generator's output for this Rust contract", () => {
  compare(generate(document));
});

test("routes cover Builds, layers, v2 drafts and health, all generated from pp-api", () => {
  assert.deepEqual(Object.keys(routes), document.routes.map((route) => route.name));
  const covered = Object.values(routes).map((route) => `${route.method} ${route.path}`);
  for (const required of ["GET /api/v2/plans", "GET /api/v2/plans/{id}", "GET /api/v2/plans/{id}/layers", "GET /api/v2/plans/{id}/drafts", "GET /api/v2/plans/{id}/drafts/{draft_id}", "PATCH /api/v2/plans/{id}/drafts/{draft_id}/parts", "POST /api/v2/plans/{id}/drafts/{draft_id}/abandon", "GET /health"]) assert(covered.includes(required), required);
  // Health and the account routes a signed-out owner needs answer without a credential.
  const anonymous = ["readHealth", "readAuthStatus", "signIn", "registerOwner", "signOut", "requestPasswordReset", "redeemPasswordReset", "redeemPairingCode"];
  for (const name of anonymous) assert.equal(routes[name].auth, "none", name);
  assert(Object.entries(routes).filter(([name]) => !anonymous.includes(name)).every(([, route]) => route.auth === "credential"));
  assert.equal(routePath("editDraftParts", { id: 7, draft_id: Number.MAX_SAFE_INTEGER }), "/api/v2/plans/7/drafts/9007199254740991/parts");
  assert.throws(() => routePath("readBuild", { id: UNSAFE }), RangeError);
  assert.throws(() => routePath("readBuild", { id: 0 }), RangeError);
  assert.equal(routePath("undoFarmLogEntry", { id: "checkoff_burst:1" }), "/api/v2/farm-log/checkoff_burst%3A1/undo");
  assert.throws(() => routePath("undoFarmLogEntry", { id: "" }), RangeError);
  assert.throws(() => routePath("undoFarmLogEntry", { id: 1 }), RangeError);
  assert.throws(() => routePath("readBuild", { id: "1" }), RangeError);
});

test("password recovery uses the Rust auth paths", () => {
  assert.equal(routePath("requestPasswordReset", {}), "/auth/forgot-password");
  assert.equal(routePath("redeemPasswordReset", {}), "/auth/reset-password");
});

test("every DTO has accepted Rust fixtures", () => {
  assert.deepEqual(Object.keys(dtoSchemas).sort(), Object.keys(document.dtos).sort());
  for (const name of Object.keys(dtoSchemas)) assert(document.fixtures.some((fixture) => fixture.dto === name && fixture.rust_accepts), name);
});

test("proposal decisions use text IDs and staging uses the reviewed draft route", () => {
  assert.equal(routePath("applyProposal", { id: "proposal-2" }), "/api/v2/proposals/proposal-2/apply");
  assert.equal(routePath("dismissProposal", { id: "proposal-2" }), "/api/v2/proposals/proposal-2/dismiss");
  assert.equal(routePath("stageDraftProposal", { id: 7, draft_id: 11 }), "/api/v2/plans/7/drafts/11/propose");
});

test("every Rust BuildWorkflow fixture parses and round-trips through dtoSchemas.BuildWorkflow", () => {
  const workflows = document.fixtures.filter((fixture) => fixture.dto === "BuildWorkflow" && fixture.rust_accepts);
  assert(workflows.length > 0);
  for (const fixture of workflows) assert.deepEqual(dtoSchemas.BuildWorkflow.parse(fixture.value), fixture.value, fixture.name);
});

test("descriptor tables hold Rust's rows, parse with their DTO and cover the key enum", () => {
  assert(document.descriptors.length > 0);
  for (const table of document.descriptors) {
    const generated = client[table.name];
    assert.deepEqual(Object.values(generated), table.values, table.name);
    const schema = dtoSchemas[table.dto];
    for (const [key, row] of Object.entries(generated)) {
      assert.deepEqual(schema.parse(row), row, `${table.name}.${key}`);
      assert.equal(row[table.key], key);
    }
    assert.deepEqual(Object.keys(generated), schema.shape[table.key].options);
  }
});

test("a descriptor table missing a key value is refused", () => {
  const changed = JSON.parse(JSON.stringify(document));
  changed.descriptors[0].values.pop();
  assert.throws(() => generate(changed), /must list every/);
});

// Members a body may omit: RFC 9457 problem members, `modules` (Rust-only runtime),
// the Health members Node's `/health` never sends, and Build history's `undo`, which only
// bursts and sends carry, with its `reason` only when refused, and `restorable`, which only
// snapshots carry (docs/build-history.md).
const optionalMembers = {
  // Sent only when a pin is stored (skip_serializing_if).
  TlsPin: new Set(["sha256_prefix", "pinned_at"]),
  Problem: new Set(["code", "detail", "errors"]),
  Health: new Set(["modules", "degraded_detail", "single_user_auth", "single_user_setup_required", "owner_mapping_required", "github_oauth_configured", "discord_oauth_configured"]),
  AuthStatus: new Set(["recovery_email_available"]),
  VerifyBatchRequest: new Set(["beds.*.decisions.*.reason", "beds.*.decisions.*.note"]),
  ClaimUnattributedRequest: new Set(["selected_stl_basenames"]),
  ManualBurstRequest: new Set(["units.*.printed", "units.*.assembled"]),
  RegisterRequest: new Set(["display_name"]),
  RedeemPairingCode: new Set(["device_name"]),
  // GRE-2225 read enrichments: omitted while unknown (skip_serializing_if).
  // GRE-1029: always sent; optional so older queue fakes still parse.
  SendQueue: new Set(["version"]),
  // Exactly one of the three places; the route refuses any other mix.
  ReorderSendRequest: new Set(["position", "before_id", "to_top"]),
  // GRE-2234: the item's own printer when absent; receipts always send the token, null included.
  RequeueSendRequest: new Set(["target_printer_id"]),
  QueueMoveReceipt: new Set(["undo_token"]),
  BulkMoveReceipt: new Set(["undo_token"]),
  ScheduleView: new Set(["printers.*.loaded_filaments.*.material", "printers.*.loaded_filaments.*.color_hex", "printers.*.loaded_filaments.*.spool_id", "printers.*.loaded_filaments.*.spool_name", "printers.*.loaded_filaments.*.remaining_grams"]),
  FarmPrinterList: new Set(["printers.*.active_filename", "printers.*.result_id", "printers.*.started_at", "printers.*.elapsed_seconds", "printers.*.remaining_seconds", "printers.*.loaded_filaments.*.material", "printers.*.loaded_filaments.*.color_hex", "printers.*.loaded_filaments.*.spool_id", "printers.*.loaded_filaments.*.spool_name", "printers.*.loaded_filaments.*.remaining_grams"]),
  CheckoffResultList: new Set(["results.*.started_at", "results.*.grams", "results.*.grams_basis", "results.*.filament_color_id", "results.*.filament_label", "results.*.material", "results.*.color_hex"]),
  FilamentShortfalls: new Set(["filaments.*.material", "filaments.*.color_hex"]),
  BuildHistoryPage: new Set(["entries.*.undo", "entries.*.undo.reason", "entries.*.undo.detail", "entries.*.undo.scope", "entries.*.restorable"]),
  // Sent only while the desktop rebuild runtime flag is on (skip_serializing_if).
  SourceList: new Set(["sources.*.catalog_metadata_version"]),
  BuildHistoryUndo: new Set(["entry.undo", "entry.undo.reason", "entry.undo.detail", "entry.undo.scope", "entry.restorable"]),
  // Accept's serde defaults: no remap, and no header version for a draft without a header row.
  AcceptDraftRequest: new Set(["remap_checkoff_links", "expected_header_version"]),
  // Create takes `enabled` (default true) and only the credential fields its kind uses; an edit sends only the fields it changes.
  CreateIntegrationRequest: new Set(["enabled", "username", "api_key", "password"]),
  // Build create needs only a name; a base Source is optional.
  CreateBuildRequest: new Set(["base_project_id"]),
  // Build promote takes optional order_number and expected_parent_version.
  PromoteBuildRequest: new Set(["order_number", "expected_parent_version"]),
  // Source create needs only a name; the core stores defaults for the rest (GRE-1490).
  CreateSourceRequest: new Set(["url", "branch", "tag", "source_kind", "role", "metadata"]),
  UpdateIntegrationRequest: new Set(["expected_revision", "name", "base_url", "enabled", "username", "api_key", "password"]),
  // Create defaults the margin and slot count; an edit sends only the fields it changes.
  CreatePrinterRequest: new Set(["margin_mm", "max_filament_slots", "integration_id"]),
  SetLoadedFilamentsRequest: new Set(["slots.*.filament_color_id", "slots.*.label", "slots.*.spool_id"]),
  UpdatePrinterRequest: new Set(["name", "model", "bed_width_mm", "bed_depth_mm", "bed_height_mm", "margin_mm", "max_filament_slots", "integration_id"]),
};

test("generate refuses x-trim-js except as true on a length-bounded string", () => {
  const generating = (change) => {
    const copy = globalThis.structuredClone(document);
    change(copy.dtos.CreateBuildRequest.definitions.BuildName);
    return () => generate(copy);
  };
  const unbounded = (name) => {
    delete name.minLength;
    delete name.maxLength;
  };
  const boolean = (name) => {
    unbounded(name);
    delete name["x-unicode-scalar"];
    name.type = "boolean";
  };
  assert.throws(generating(boolean), /x-trim-js applies only to a string schema/);
  assert.throws(generating((name) => (name["x-trim-js"] = false)), /x-trim-js must be true, on a length-bounded string/);
  assert.throws(generating(unbounded), /x-trim-js must be true, on a length-bounded string/);
  assert.doesNotThrow(generating(() => {}));
});

for (const fixture of document.fixtures) {
  test(`${fixture.dto} ${fixture.name}: agrees with Rust and round-trips`, () => {
    const schema = dtoSchemas[fixture.dto];
    const parsed = schema.safeParse(fixture.value);
    assert.equal(parsed.success, fixture.rust_accepts, JSON.stringify(parsed.error?.issues));
    if (!fixture.rust_accepts) return;
    // Unicode text, nulls and safe-integer extremes come back unchanged.
    assert.deepEqual(parsed.data, fixture.value);
    const strict = requestDtos.has(fixture.dto);
    for (const [path, value] of nodes(fixture.value)) {
      const where = `${fixture.dto} ${fixture.name} at ${path.join(".") || "(root)"}`;
      // Any JSON is valid under z.json(); a record keeps every key and may omit any.
      const shape = shapeAt(schema, fixture.value, path);
      if (shape.json) continue;
      const rejects = (next, why) => assert.equal(schema.safeParse(replaced(fixture.value, path, next)).success, false, `${where}: ${why}`);
      if (value && typeof value === "object" && !Array.isArray(value) && !shape.record) {
        // Requests reject unknown keys like serde's deny_unknown_fields; responses strip them.
        const extended = schema.safeParse(replaced(fixture.value, path, (object) => ({ ...object, unknown_key: 1 })));
        if (strict) assert.equal(extended.success, false, `${where}: request must reject unknown keys`);
        else assert.deepEqual(extended.data, fixture.value, `${where}: response must strip unknown keys`);
      }
      const member = path.map((key) => (/^\d+$/.test(key) ? "*" : key)).join(".");
      const optional = optionalMembers[fixture.dto]?.has(member);
      if (path.length > 0 && !/^\d+$/.test(path.at(-1)) && !optional && !shape.entry) {
        // Every covered field is required: omitted is never the same as null.
        rejects(() => undefined, "omitted field accepted");
      }
      if (path.length > 0) rejects(wrongType, "wrong type accepted");
      if (Number.isInteger(value)) {
        rejects(() => UNSAFE, "unsafe integer accepted");
        rejects((number) => number + 0.5, "fraction accepted");
      }
    }
  });
}

test("readJob parses the job a Source upload answers with", () => {
  const fixture = document.fixtures.find((entry) => entry.dto === "JobSnapshot" && entry.name === "source-import-failed");
  assert(fixture);
  const parsed = routes.readJob.response.safeParse(fixture.value);
  assert.equal(parsed.success, true, JSON.stringify(parsed.error?.issues));
  assert.equal(parsed.data.kind, "supplied-source-import");
});

test("Health decodes Node's captured /health bodies and Rust-only bodies with and without modules", () => {
  const nodeCases = JSON.parse(readFileSync(new URL("../../../fixtures/parity/auth-health/node.json", import.meta.url), "utf8")).cases.filter((entry) => entry.node.status === 200);
  assert(nodeCases.length > 0);
  for (const entry of nodeCases) assert.equal(dtoSchemas.Health.safeParse(entry.node.body).success, true, entry.name);
  const rust = document.fixtures.filter((fixture) => fixture.dto === "Health");
  for (const name of ["ready", "node-mode-no-modules", "modules-unreadable"]) assert(rust.some((fixture) => fixture.name === name), name);
  const unreadable = rust.find((fixture) => fixture.name === "modules-unreadable").value;
  assert(unreadable.modules.length === 5 && unreadable.modules.every((module) => module.reason === "setting_unreadable"));
});

test("hand edits and stray files fail the check without cargo", () => {
  const copy = mkdtempSync(join(process.env.TMPDIR ?? tmpdir(), "pp-rust-client-edit-"));
  try {
    cpSync(packageSource, copy, { recursive: true });
    verifyIntegrity(copy);
    const path = join(copy, "schemas/Health.generated.ts");
    writeFileSync(path, readFileSync(path, "utf8").replace("z.boolean()", "z.any()"));
    assert.throws(() => verifyIntegrity(copy), /hand edit detected/);
    cpSync(packageSource, copy, { recursive: true });
    writeFileSync(join(copy, "extra.ts"), "export {};\n");
    assert.throws(() => verifyIntegrity(copy), /only generated files/);
  } finally {
    rmSync(copy, { recursive: true, force: true });
  }
});

test("a changed Rust schema is drift", () => {
  const changed = JSON.parse(JSON.stringify(document));
  changed.dtos.Health.required = changed.dtos.Health.required.filter((key) => key !== "ok");
  assert.throws(() => compare(generate(changed)), /drift from Rust/);
  const unsupported = JSON.parse(JSON.stringify(document));
  unsupported.dtos.Health.properties.ok.format = "float";
  assert.throws(() => generate(unsupported), /Unsupported/);
});

test("new routes and DTOs leave existing route and schema modules unchanged", () => {
  const before = generate(document);
  const changed = JSON.parse(JSON.stringify(document));
  changed.dtos.IsolatedResponse = { $schema: document.dialect, type: "object", properties: { ok: { type: "boolean" } }, required: ["ok"] };
  changed.routes.push({ name: "readIsolated", method: "GET", path: "/isolated", auth: "credential", response: "IsolatedResponse" });
  const after = generate(changed);
  assert(after["routes/readIsolated.generated.ts"]);
  assert(after["schemas/IsolatedResponse.generated.ts"]);
  for (const [name, text] of Object.entries(before)) {
    if (name.startsWith("routes/") || name.startsWith("schemas/")) assert.equal(after[name], text, name);
  }
  // Reordering DTO discovery must not change dependency imports or modules.
  changed.dtos = Object.fromEntries(Object.entries(changed.dtos).reverse());
  assert.deepEqual(generate(changed), after);
});

test("generation removes obsolete modules and check refuses missing or extra modules", () => {
  const copy = mkdtempSync(join(process.env.TMPDIR ?? tmpdir(), "pp-rust-client-layout-"));
  try {
    const files = generate(document);
    writeGenerated(files, copy);
    const route = "routes/readHealth.generated.ts";
    rmSync(join(copy, route));
    assert.throws(() => verifyIntegrity(copy), /no missing files/);
    writeGenerated(files, copy);
    writeFileSync(join(copy, "routes/obsolete.generated.ts"), files[route]);
    assert.throws(() => verifyIntegrity(copy), /only generated files/);
    writeGenerated(files, copy);
    compare(files, copy);
    const changed = JSON.parse(JSON.stringify(document));
    changed.routes = changed.routes.filter((route) => route.name !== "readHealth");
    writeGenerated(generate(changed), copy);
    compare(generate(changed), copy);
    assert.throws(() => readFileSync(join(copy, route)), /ENOENT/);
  } finally {
    rmSync(copy, { recursive: true, force: true });
  }
});

test("route names can be keywords or match helpers and schemas, and reference-only definitions typecheck", () => {
  // Stay below web/ so TypeScript resolves this package's Zod dependency.
  const copy = mkdtempSync(join(packageSource, "..", ".client-typecheck-"));
  try {
    const files = generate({
      generator: document.generator, schemars: document.schemars, dialect: document.dialect,
      dtos: { Example: {
        $schema: document.dialect, $ref: "#/definitions/Alias",
        definitions: { Alias: { $ref: "#/definitions/Leaf" }, Leaf: { type: "boolean" } },
      } },
      descriptors: [],
      routes: ["routes", "routePath", "exampleSchema", "class", "delete", "null"].map((name) => ({
        name, method: "GET", path: "/example", auth: "none", response: "Example",
      })),
    });
    writeGenerated(files, copy);
    const program = ts.createProgram(Object.keys(files).map((name) => join(copy, name)), {
      noEmit: true, strict: true, noUnusedLocals: true, skipLibCheck: true,
      target: ts.ScriptTarget.ESNext, module: ts.ModuleKind.NodeNext,
      moduleResolution: ts.ModuleResolutionKind.NodeNext,
    });
    assert.deepEqual(ts.getPreEmitDiagnostics(program).map((diagnostic) => ts.flattenDiagnosticMessageText(diagnostic.messageText, "\n")), []);
  } finally {
    rmSync(copy, { recursive: true, force: true });
  }
});
