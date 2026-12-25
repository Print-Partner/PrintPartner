import type { RouteRequest, RouteResponse } from "@print-partner/rust-client";
import { useQuery, useQueryClient, type UseQueryResult } from "@tanstack/react-query";
import { useId, useLayoutEffect, useState, type ComponentProps, type FormEvent, type ReactNode } from "react";
import { CoreError, sentSignedOut } from "../core/client";
import { readCore, RequestContractError, writeCore } from "../core/rust";
import { reason, resendable } from "../core/writes";
import { Dialog } from "../frame/Dialog";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import { endPress } from "../frame/press";
import { NextStep } from "../frame/SignedOutBanner";
import {
  HIDDEN_NOTE,
  integrationsQuery,
  missingPrinterCredentialText,
  shownAddress,
  UNSHOWN_ADDRESS,
} from "./connections";

type Printer = RouteResponse<"listPrinters">["printers"][number];
type Integration = RouteResponse<"createIntegration">;
type NewIntegration = RouteRequest<"createIntegration">;
type IntegrationPatch = RouteRequest<"updateIntegration">;
type PrinterConfig = RouteResponse<"readPrinter">;
type PrinterPatch = RouteRequest<"updatePrinter">;
type Probe = RouteResponse<"probePrinter">;
type Kind = "moonraker" | "prusalink";

const KIND_NAMES = { moonraker: "Moonraker", prusalink: "PrusaLink", bambu: "Bambu" } as const;

/** The same cached `GET /api/v2/printers` the Farm screen reads. */
const printersQuery = {
  queryKey: ["core", "printers"],
  queryFn: ({ signal }: { signal: AbortSignal }) => readCore("listPrinters", {}, signal),
} as const;

const freshPrinters = () =>
  readCore("listPrinters", {}, undefined, undefined, { rejectRedirect: true }).then((list) => list.printers);

const freshIntegrations = () =>
  readCore("listIntegrations", {}, undefined, undefined, { rejectRedirect: true });

const refused = (failure: unknown) =>
  failure instanceof RequestContractError ||
  (failure instanceof CoreError && failure.problem && failure.status >= 400 && failure.status < 500 && !sentSignedOut(failure));

/** The forms' names for request fields, by the JSON Pointer the core answers. */
const FIELD_NAMES: Record<string, string> = {
  "/name": "Name",
  "/base_url": "Address",
  "/api_key": "API key",
  "/username": "Username",
  "/password": "Password",
  "/model": "Model",
};

/** The core's own reason. A refusal that names fields gives each field with its reason. */
const why = (failure: unknown) =>
  failure instanceof CoreError && failure.errors.length > 0
    ? failure.errors.map(({ pointer, detail }) => `${FIELD_NAMES[pointer] ?? pointer} ${detail}`).join("; ")
    : reason(failure instanceof Error ? failure : new Error(String(failure)));

function Field({ label, name, hint, ...input }: { label: string; name: string; hint?: string } & ComponentProps<"input">) {
  const id = useId();
  return (
    <div className="pp-field">
      <label htmlFor={id}>{label}</label>
      <input id={id} name={name} aria-describedby={hint ? `${id}-hint` : undefined} {...input} />
      {hint && <span id={`${id}-hint`} className="pp-fact-detail">{hint}</span>}
    </div>
  );
}

/** A probe passes when something answered there as the chosen kind of printer. */
const answered = (result: Probe | null) => result !== null && result.reachable && result.kind !== null;

/** A failure whose message is already a full sentence for the owner. */
class Said extends Error {
  /** `next` is what to do about it. */
  constructor(message: string, readonly next?: ReactNode) {
    super(message);
  }
}

/** Runs one write at a time and keeps its failure text. Nothing is resent automatically. */
function useWrite() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<ReactNode>("");
  const run = async (write: () => Promise<void>) => {
    if (busy) return;
    setBusy(true);
    setError("");
    try {
      await write();
    } catch (failure) {
      const text = failure instanceof Said ? failure.message : why(failure);
      setError(failure instanceof Said && failure.next ? <>{text} {failure.next}</> : text);
    } finally {
      setBusy(false);
    }
  };
  return { busy, error, run };
}


/**
 * Add is two writes: the integration (address and credentials), then the printer that
 * links it. If the printer write fails, the saved integration is kept in `saved` and the
 * owner chooses "Save printer", which sends only the printer, or "Discard", which deletes
 * that integration. A failed printer write may still have applied, so both choices read
 * the list first: when a printer already links the integration the add is done, and
 * nothing is resent or deleted. The integration write can lose its answer too. The form
 * reads the integrations list before that write and keeps the ids it saw; a create with no
 * answer is then kept in `unsure`, and the next save or cancel reads the list again before
 * anything is sent. An unlinked integration that was not there before, with the same kind,
 * name and address, is the one this form saved: it is used or discarded instead of
 * creating a second. One that was already there is never touched, and two new matches
 * stop the form.
 */
function AddPrinter({ onClose, onDone }: { onClose: () => void; onDone: (text: string) => void }) {
  const [kind, setKind] = useState<Kind>("moonraker");
  const [address, setAddress] = useState("");
  const [probe, setProbe] = useState<{ of: string; result: Probe } | null>(null);
  const [saved, setSaved] = useState<Integration | null>(null);
  const [unsure, setUnsure] = useState<{ sent: NewIntegration; known: string[] } | null>(null);
  // The list could not be read to see what was saved; the form may then be closed.
  const [unchecked, setUnchecked] = useState(false);
  const write = useWrite();
  const kindId = useId();
  const target = `${kind} ${address.trim()}`;
  const checked = probe?.of === target ? probe.result : null;
  const passed = answered(checked);
  const held = saved !== null || unsure !== null;
  // The buttons change what they do, so a double click must not go on to the new ones.
  useLayoutEffect(endPress, [held, unchecked]);
  const mayAdd = held || checked !== null;
  const unread = (what: string, failure: unknown) => {
    setUnchecked(true);
    return new Said(`Could not check whether the ${what} was saved: ${why(failure)}. Nothing was sent or deleted.`,
      <NextStep here="Close this form and reopen Settings to see what was saved." later="look in Settings for what was saved." />);
  };

  /** The printer that links the saved integration, if one does. A failed read stops the action. */
  const linkedPrinter = async (integration: Integration) => {
    try {
      return (await freshPrinters()).find((printer) => printer.integration?.id === integration.id);
    } catch (failure) {
      throw unread("printer", failure);
    }
  };
  /**
   * The integration an unanswered create saved, if it did: one that was not listed before
   * the create. A failed read, or more than one such match, stops the action.
   */
  const savedAfterAll = async ({ sent, known }: NonNullable<typeof unsure>) => {
    const read = Promise.all([freshIntegrations(), freshPrinters()]);
    const [connections, printers] = await read.catch((failure: unknown) => {
      throw unread("connection", failure);
    });
    const matches = connections.integrations.filter(
      (one) =>
        !known.includes(one.id) && one.kind === sent.kind && one.name === sent.name && one.base_url === sent.base_url &&
        !printers.some((printer) => printer.integration?.id === one.id),
    );
    if (matches.length > 1) {
      setUnchecked(true);
      throw new Said("More than one new connection matches this printer, so this form cannot tell which one it saved. Nothing was sent or deleted. Close this form and reopen Settings.");
    }
    return matches[0];
  };
  const create = async (body: NewIntegration) => {
    const found = unsure && (await savedAfterAll(unsure));
    if (found) return found;
    // The ids listed before the first send: a lost answer is matched only against newer ones.
    const known = unsure?.known ?? (await freshIntegrations().then(
      (list) => list.integrations.map((one) => one.id),
      (failure: unknown) => {
        throw new Said(`Could not read the saved connections, so nothing was sent: ${why(failure)}.`);
      },
    ));
    try {
      return await writeCore("createIntegration", {}, body);
    } catch (failure) {
      if (!(failure instanceof Error && resendable(failure))) throw failure;
      setUnsure({ sent: body, known });
      throw new Said(`The connection may have been saved: ${why(failure)}.`,
        <NextStep here="Save again and this form checks before it sends anything, or cancel to discard it." later="check Integrations before you add it again." />);
    }
  };
  const check = () =>
    write.run(async () => {
      const result = await writeCore("probePrinter", {}, { kind, address: address.trim() });
      setProbe({ of: target, result });
    });
  const add = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!mayAdd) return;
    const form = new FormData(event.currentTarget);
    const text = (name: string) => String(form.get(name) ?? "").trim();
    const mm = (name: string) => Number(form.get(name));
    void write.run(async () => {
      const added = saved && (await linkedPrinter(saved));
      if (added) return onDone(`${added.name} was saved after all.`);
      const integration =
        saved ??
        (await create(unsure?.sent ?? {
          kind,
          name: text("name"),
          base_url: address.trim(),
          ...(kind === "moonraker"
            ? { api_key: text("api_key") || undefined }
            : { username: text("username") || undefined, password: text("password") || undefined }),
        }));
      setSaved(integration);
      setUnsure(null);
      try {
        await writeCore("createPrinter", {}, {
          name: text("name"),
          model: text("model"),
          bed_width_mm: mm("bed_width_mm"),
          bed_depth_mm: mm("bed_depth_mm"),
          bed_height_mm: mm("bed_height_mm"),
          integration_id: integration.id,
        });
      } catch (failure) {
        throw refused(failure)
          ? new Said(`The connection was saved, but the printer was not: ${why(failure)}. Save the printer again, or discard the connection.`)
          : new Said(
              `The connection was saved, but whether the printer was saved is not confirmed: ${why(failure)}.`,
              <NextStep here="Save the printer again to check before sending, or discard the connection." later="check the list of printers before you add it again." />,
            );
      }
      onDone(`Added ${text("name")}.`);
    });
  };
  const discard = () =>
    write.run(async () => {
      const connection = saved ?? (unsure && (await savedAfterAll(unsure)));
      if (!connection) return onClose();
      const added = await linkedPrinter(connection);
      if (added) return onDone(`${added.name} was saved after all, so its connection was kept. Delete the printer if you do not want it.`);
      await writeCore("deleteIntegration", { id: connection.id });
      onClose();
    });

  return (
    // With a connection saved or possibly saved and no printer, only "Save printer" or
    // "Discard" closes this, unless the lists could not be read to check what was saved.
    <Dialog title="Add a printer" onClose={() => (!held || unchecked) && onClose()}>
      <form onSubmit={add}>
        <fieldset disabled={held}>
          <legend>Connection</legend>
          <div className="pp-fields">
            <div className="pp-field">
              <label htmlFor={kindId}>Kind</label>
              <select id={kindId} value={kind} onChange={(event) => setKind(event.target.value as Kind)}>
                <option value="moonraker">Moonraker</option>
                <option value="prusalink">PrusaLink</option>
              </select>
            </div>
            <Field label="Address" name="address" type="url" required placeholder="http://printer.local" value={address} onChange={(event) => setAddress(event.target.value)} />
            {kind === "moonraker" ? (
              <Field label="API key (optional)" name="api_key" type="password" autoComplete="off" />
            ) : (
              <>
                <Field label="Username" name="username" autoComplete="off" />
                <Field label="Password" name="password" type="password" autoComplete="off" />
              </>
            )}
          </div>
          <p>A key or password is checked when the printer first connects, not here. It is never shown again.</p>
          <button type="button" className="pp-button" aria-disabled={!address.trim() || write.busy || undefined} onClick={() => address.trim() && void check()}>
            Check address
          </button>
        </fieldset>
        {checked && <p role="status">{passed ? "The printer answered." : `${checked.reason} You can save it anyway, for a printer that is switched off.`}</p>}
        <div className="pp-fields">
          <Field label="Name" name="name" required maxLength={200} />
          <Field label="Model" name="model" required maxLength={200} />
          {SIDES.map((side) => (
            <Field key={side} {...bedInput(side)} required />
          ))}
        </div>
        {write.error && <p role="alert" className="pp-field-error">{write.error}</p>}
        <div className="pp-dialog-actions">
          {unchecked && <button type="button" className="pp-button" onClick={onClose}>Close</button>}
          <button type="button" className="pp-button" onClick={() => void (held ? discard() : onClose())}>
            {held ? "Discard" : "Cancel"}
          </button>
          <button type="submit" className="pp-button pp-button-primary" aria-disabled={!mayAdd || write.busy || undefined}>
            {held || passed || !checked ? "Save printer" : "Save anyway"}
          </button>
        </div>
        {!mayAdd && <p>Check the address before saving.</p>}
      </form>
    </Dialog>
  );
}

const SIDES = ["width", "depth", "height"] as const;

const bedInput = (side: (typeof SIDES)[number]) =>
  ({ label: `Bed ${side} (mm)`, name: `bed_${side}_mm` as const, type: "number", min: 1, max: 10000, step: 1 }) as const;

/**
 * The request fields an earlier Save of this form sent without hearing whether they were saved. The
 * core can hold what that Save sent, so the next one sends them again, also when they are back at
 * what the form was opened with.
 */
type Unsure = ReadonlySet<string>;

/** What the form changes on the printer: its name, and each side of the bed that was given another size. */
function printerPatch(form: FormData, printer: Printer, config: PrinterConfig | undefined, unsure: Unsure): PrinterPatch {
  const name = String(form.get("name") ?? "").trim();
  const patch: PrinterPatch = name === printer.name && !unsure.has("name") ? {} : { name };
  for (const side of SIDES) {
    const field = `bed_${side}_mm` as const;
    const text = String(form.get(field) ?? "").trim();
    // An empty field is a side whose size stays unknown.
    if (!config || text === "") continue;
    const size = Number(text);
    if (size !== config[field] || unsure.has(field)) patch[field] = size;
  }
  return patch;
}

/**
 * The printer's bed size. A bed with no height, as an import can bring, is not offered for Plates.
 * An import can also bring a size outside the limits, which must not keep the rest from being saved.
 */
function BedFields({ config, unsure }: { config: UseQueryResult<PrinterConfig>; unsure: Unsure }) {
  if (config.data) {
    return SIDES.map((side) => {
      const input = bedInput(side);
      const stored = config.data[input.name];
      return (
        <Field key={side} {...input} min={Math.min(input.min, stored ?? input.min)} max={Math.max(input.max, stored ?? input.max)}
          required={stored !== null || unsure.has(input.name)} defaultValue={stored ?? ""} />
      );
    });
  }
  if (config.isFetching) return <p className="pp-muted">Reading the bed size.</p>;
  return (
    <div>
      <p>The bed size did not load, so it cannot be edited here.</p>
      <button type="button" className="pp-button" onClick={() => void config.refetch()}>Reload bed size</button>
    </div>
  );
}

/** The secret a kind signs in with, and whether one is stored. */
const secretOf = (stored: Integration) =>
  stored.kind === "prusalink"
    ? { field: "password" as const, word: "password", one: "A password", held: stored.has_password }
    : { field: "api_key" as const, word: "API key", one: "An API key", held: stored.has_api_key };

/** What the form changes on the connection: only what the owner touched, never a value it was not given. */
function connectionPatch(form: FormData, stored: Integration, unsure: Unsure): IntegrationPatch {
  const text = (name: string) => String(form.get(name) ?? "").trim();
  const secret = secretOf(stored);
  const patch: IntegrationPatch = {};
  if (text("address") !== formAddress(stored) || unsure.has("base_url")) patch.base_url = text("address");
  if (form.get("remove_secret")) patch[secret.field] = null;
  else if (text("secret")) patch[secret.field] = text("secret");
  if (stored.kind === "prusalink" && (text("username") !== (stored.username ?? "") || unsure.has("username"))) patch.username = text("username") || null;
  return patch;
}

/**
 * The address the edit form starts from: the stored one without any sign-in details. Saving
 * it unchanged sends no address, so the stored one stays as it is.
 */
const formAddress = (stored: Integration) => shownAddress(stored.base_url)?.text ?? "";

/** The address and credentials of a Moonraker or PrusaLink connection. A secret is write-only. */
function ConnectionFields({ stored, locked }: { stored: Integration; locked: boolean }) {
  const [address, setAddress] = useState(formAddress(stored));
  const noteId = useId();
  const secret = secretOf(stored);
  const shown = shownAddress(stored.base_url);
  const moved = address.trim() !== formAddress(stored);
  return (
    <fieldset disabled={locked}>
      <legend>Connection</legend>
      <div className="pp-fields">
        <Field label="Address" name="address" type="url" required value={address} onChange={(event) => setAddress(event.target.value)} />
        {shown?.hidden && <p>{HIDDEN_NOTE}</p>}
        {shown?.text === null && <p>{UNSHOWN_ADDRESS} Enter it again to save.</p>}
        {stored.kind === "prusalink" && <Field label="Username" name="username" autoComplete="off" defaultValue={stored.username ?? ""} />}
        <Field label={`New ${secret.word}`} name="secret" type="password" autoComplete="off" aria-describedby={noteId} />
      </div>
      <p id={noteId} data-credential-status={secret.held ? undefined : "missing"}>
        {secret.held
          ? `${secret.one} is set. Leave the field empty to keep it.`
          : stored.kind === "prusalink"
            ? "No password is set. Enter the password here if this installation was restored from a backup."
            : "No API key is set. Enter one here if your printer requires an API key after a backup restore."}
      </p>
      {secret.held && (
        <label>
          <input type="checkbox" name="remove_secret" /> Remove the stored {secret.word}
        </label>
      )}
      {moved && secret.held && (
        <p role="status">The address changed, so enter the {secret.word} again or remove it: a stored {secret.word} is never sent to a new address.</p>
      )}
    </fieldset>
  );
}

/** Why a printer's connection cannot be edited right now. Its name still can. */
function ConnectionNote({ printer, connections }: { printer: Printer; connections: UseQueryResult<RouteResponse<"listIntegrations">> }) {
  if (!printer.integration) return <p>This printer has no connection. Only its name and bed size can be changed.</p>;
  if (connections.isPending) return <p role="status">Loading the connection.</p>;
  if (!connections.isError) return <p>This printer's connection cannot be edited here. Only its name and bed size can be changed.</p>;
  return (
    <div role="alert" className="pp-banner" data-kind="error">
      <p>Could not load the connection: {why(connections.error)}. Only the name and bed size can be changed.</p>
      <button type="button" className="pp-button" onClick={() => void connections.refetch()}>Reload connection</button>
    </div>
  );
}

/**
 * Edit is the connection (address and credentials), then the printer's name and bed size. The
 * connection goes first, so a refused connection change leaves those as they were. A key
 * or password is write-only: the form says whether one is stored and never shows it. When
 * the address changes, the core takes a stored secret only if it is sent again or removed,
 * so the form asks for it and says why. Saving without it shows the core's refusal.
 */
function EditPrinter({ printer, onClose, onDone }: { printer: Printer; onClose: () => void; onDone: (text: string) => void }) {
  const connections = useQuery(integrationsQuery);
  // Read once each time this opens: a later read would change what "not touched" means.
  const config = useQuery({
    queryKey: ["core", "printer", printer.id],
    queryFn: ({ signal }) => readCore("readPrinter", { id: printer.id }, signal),
    staleTime: Infinity,
    gcTime: 0,
  });
  const [connectionSaved, setConnectionSaved] = useState(false);
  const [unsure, setUnsure] = useState<Unsure>(new Set());
  const write = useWrite();
  const stored = connections.data?.integrations.find(
    (one) => one.id === printer.integration?.id && (one.kind === "moonraker" || one.kind === "prusalink"),
  );
  /** Keeps what `patch` sent when its answer does not say whether it was saved. */
  const keepUnsure = (patch: object) => (failure: unknown) => {
    if (!refused(failure)) setUnsure((before) => new Set([...before, ...Object.keys(patch)]));
    throw failure;
  };
  const save = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    const name = String(form.get("name") ?? "").trim();
    const patch = stored && !connectionSaved ? connectionPatch(form, stored, unsure) : {};
    void write.run(async () => {
      let savedConnection = connectionSaved;
      if (stored && Object.keys(patch).length > 0) {
        await writeCore("updateIntegration", { id: stored.id }, patch).catch(keepUnsure(patch));
        setConnectionSaved(true);
        savedConnection = true;
      }
      const changes = printerPatch(form, printer, config.data, unsure);
      const keys = Object.keys(changes);
      if (keys.length > 0) {
        const what = !changes.name ? "bed size" : keys.length > 1 ? "name and bed size" : "name";
        const was = keys.length > 1 && changes.name ? "were" : "was";
        await writeCore("updatePrinter", { id: printer.id }, changes).catch(keepUnsure(changes)).catch((failure: unknown) => {
          const note = savedConnection ? " The connection change was saved." : "";
          throw new Said(
            refused(failure)
              ? `The ${what} ${was} not saved: ${why(failure)}.${note}`
              : `Whether the ${what} ${was} saved is not confirmed: ${why(failure)}.${note}`,
          );
        });
      }
      onDone(`Saved ${name}.`);
    });
  };
  const loading = printer.integration !== null && connections.isPending;
  return (
    <Dialog title={`Edit ${printer.name}`} onClose={onClose}>
      <form onSubmit={save}>
        <div className="pp-fields">
          <Field label="Name" name="name" required maxLength={200} defaultValue={printer.name} />
          <BedFields config={config} unsure={unsure} />
        </div>
        {stored ? <ConnectionFields stored={stored} locked={connectionSaved} /> : <ConnectionNote printer={printer} connections={connections} />}
        {write.error && <p role="alert" className="pp-field-error">{write.error}</p>}
        <div className="pp-dialog-actions">
          <button type="button" className="pp-button" onClick={onClose}>{connectionSaved ? "Close" : "Cancel"}</button>
          <button type="submit" className="pp-button pp-button-primary" aria-disabled={write.busy || loading || undefined}>
            Save changes
          </button>
        </div>
      </form>
    </Dialog>
  );
}

/**
 * Delete is the printer, then its integration when no other printer links it. The core
 * does not refuse to delete an integration a printer still links, and the listed printers
 * can be out of date, so the list is read again before that second write: the integration
 * is kept when another printer links it, or when that read fails. If the second write
 * fails the dialog says the printer is gone and offers that write again.
 */
function RemovePrinter({ printer, shared, onClose, onRemoved }: { printer: Printer; shared: boolean; onClose: () => void; onRemoved: (text: string) => void }) {
  const [printerGone, setPrinterGone] = useState(false);
  const [connectionUncertain, setConnectionUncertain] = useState(false);
  const write = useWrite();
  // "Delete printer" becomes "Delete connection", which is for the user to press.
  useLayoutEffect(endPress, [printerGone]);
  const link = shared ? null : printer.integration;
  const remove = () =>
    write.run(async () => {
      if (!printerGone) await writeCore("deletePrinter", { id: printer.id });
      setPrinterGone(true);
      const done = (kept = "") => onRemoved(`Deleted ${printer.name}.${kept}`);
      const connection = printer.integration;
      if (!connection) return done();
      let fresh: Printer[];
      if (connectionUncertain) {
        const [connections, printers] = await Promise.all([freshIntegrations(), freshPrinters()]).catch((failure: unknown) => {
          throw new Said(`The printer was deleted, and whether its connection was deleted is still not confirmed: ${why(failure)}.`);
        });
        if (!connections.integrations.some((one) => one.id === connection.id)) {
          return done(" Its connection was deleted after all.");
        }
        fresh = printers;
      } else {
        const read = await freshPrinters().catch(() => null);
        if (!read) return done(" Its connection was kept, because the printers could not be read to check that no other printer uses it.");
        fresh = read;
      }
      if (fresh.some((other) => other.id !== printer.id && other.integration?.id === connection.id)) {
        return done(" Its connection is used by another printer and was kept.");
      }
      try {
        await writeCore("deleteIntegration", { id: connection.id });
      } catch (failure) {
        const definite =
          refused(failure) &&
          !(connectionUncertain && failure instanceof CoreError && failure.status === 404);
        setConnectionUncertain(!definite);
        throw new Said(
          definite
            ? `The printer was deleted, but its connection was not: ${why(failure)}.`
            : `The printer was deleted, but whether its connection was deleted is not confirmed: ${why(failure)}.`,
        );
      }
      done();
    });
  return (
    <Dialog title={`Delete ${printer.name}?`} onClose={onClose}>
      <p>
        {link
          ? `This deletes the printer and its ${KIND_NAMES[link.kind]} connection, with the saved address and credentials. The connection is kept if another printer uses it.`
          : shared
            ? "This deletes the printer. Its connection is used by another printer and stays."
            : "This deletes the printer."}
      </p>
      <p>Builds, history and finished work stay in place. Nothing is sent to the printer.</p>
      {write.error && <p role="alert" className="pp-field-error">{write.error}</p>}
      <div className="pp-dialog-actions">
        <button type="button" className="pp-button" onClick={onClose}>{printerGone ? "Close" : "Cancel"}</button>
        <button type="button" className="pp-button pp-button-primary" aria-disabled={write.busy || undefined} onClick={() => void remove()}>
          {printerGone ? "Delete connection" : "Delete printer"}
        </button>
      </div>
    </Dialog>
  );
}

function PrinterRow({ printer, missingCredentials, offline, onOpen }: {
  printer: Printer;
  missingCredentials: string | null;
  offline: boolean;
  onOpen: (next: { edit: Printer } | { remove: Printer }) => void;
}) {
  return (
    <div className="pp-fact" data-printer={printer.id}>
      <dt>{printer.name}</dt>
      <dd>
        {printer.model}
        <span className="pp-fact-detail">{printer.integration ? KIND_NAMES[printer.integration.kind] : "No connection"}</span>
        {missingCredentials && (
          <span className="pp-fact-detail" data-credential-status="missing">
            {missingCredentials}
          </span>
        )}
        <div className="pp-row-actions">
          <button type="button" className="pp-button" aria-disabled={offline || undefined} onClick={() => onOpen({ edit: printer })}>
            Edit {printer.name}
          </button>
          <button type="button" className="pp-button" aria-disabled={offline || undefined} onClick={() => onOpen({ remove: printer })}>
            Delete {printer.name}
          </button>
        </div>
      </dd>
    </div>
  );
}

function PrinterList({ list, isError, integrations, offline, onOpen }: {
  list: Printer[] | undefined;
  isError: boolean;
  integrations: Integration[] | undefined;
  offline: boolean;
  onOpen: (next: { edit: Printer } | { remove: Printer }) => void;
}) {
  if (!list) return isError ? null : <p role="status">Loading printers.</p>;
  if (list.length === 0) return <p>No printers yet. Add one to see it on Farm.</p>;
  const byId = new Map((integrations ?? []).map((one) => [one.id, one]));
  return (
    <dl className="pp-facts">
      {list.map((printer) => {
        const linked = printer.integration ? byId.get(printer.integration.id) : undefined;
        return (
          <PrinterRow
            key={printer.id}
            printer={printer}
            missingCredentials={linked ? missingPrinterCredentialText(linked) : null}
            offline={offline}
            onOpen={onOpen}
          />
        );
      })}
    </dl>
  );
}

/** The saved printers, with add, edit and delete. */
export function PrintersSection() {
  const client = useQueryClient();
  const connection = useConnection();
  const offline = connection !== "online";
  const printers = useQuery(printersQuery);
  const connections = useQuery(integrationsQuery);
  const [dialog, setDialog] = useState<"add" | { edit: Printer } | { remove: Printer } | null>(null);
  const [message, setMessage] = useState("");
  const list = printers.data?.printers;
  // A write may have applied even when its answer was lost, so every close reads again.
  const close = (text = "") => {
    setDialog(null);
    setMessage(text);
    void client.invalidateQueries({ queryKey: ["core", "printers"] });
    void client.invalidateQueries({ queryKey: integrationsQuery.queryKey });
  };
  const open = (next: NonNullable<typeof dialog>) => {
    if (offline) return;
    setMessage("");
    setDialog(next);
  };
  return (
    <>
      {connection === "offline" && <p>{OFFLINE_REASON}</p>}
      {message && <p role="status">{message}</p>}
      {printers.isError && (
        <div role="alert" className="pp-banner" data-kind="error">
          <p>{list ? "Could not refresh the printers, so this list may be out of date" : "Could not load the printers"}: {why(printers.error)}</p>
          <button type="button" className="pp-button" onClick={() => void printers.refetch()}>Reload printers</button>
        </div>
      )}
      <PrinterList
        list={list}
        isError={printers.isError}
        integrations={connections.data?.integrations}
        offline={offline}
        onOpen={open}
      />
      {list && (
        <button type="button" className="pp-button" aria-disabled={offline || undefined} onClick={() => open("add")}>
          Add a printer
        </button>
      )}
      {dialog === "add" && <AddPrinter onClose={() => close()} onDone={close} />}
      {dialog && dialog !== "add" && "edit" in dialog && <EditPrinter printer={dialog.edit} onClose={() => close()} onDone={close} />}
      {dialog && dialog !== "add" && "remove" in dialog && (
        <RemovePrinter
          printer={dialog.remove}
          shared={dialog.remove.integration !== null && (list ?? []).some((other) => other.id !== dialog.remove.id && other.integration?.id === dialog.remove.integration?.id)}
          onClose={() => close()}
          onRemoved={close}
        />
      )}
    </>
  );
}
