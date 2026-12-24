import type { RouteResponse } from "@print-partner/rust-client";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useId, useRef, useState, type ReactNode } from "react";
import { dateText } from "../builds/format";
import { CoreError, sentSignedOut } from "../core/client";
import { readCore, RequestContractError, writeCore } from "../core/rust";
import { reason } from "../core/writes";
import { Dialog } from "../frame/Dialog";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import { NextStep } from "../frame/SignedOutBanner";
import {
  HIDDEN_NOTE,
  type Integration,
  integrationsQuery,
  missingIntegrationCredentialText,
  needsCredentialReentry,
  shownAddress,
  UNSHOWN_ADDRESS,
} from "./connections";
import { SpoolmanDialog, type SpoolmanAction } from "./SpoolmanDialog";

const KIND_NAMES: Record<Integration["kind"], string> = {
  moonraker: "Moonraker",
  prusalink: "PrusaLink",
  spoolman: "Spoolman",
  bambu: "Bambu",
  home_assistant: "Home Assistant",
  ai_assistant: "AI assistant",
  slicer_sidecar: "Slicer sidecar",
};

const pinQuery = (id: string) =>
  ({
    queryKey: ["core", "integrations", id, "tls-pin"],
    queryFn: ({ signal }: { signal: AbortSignal }) =>
      readCore("readTlsPin", { id }, signal, undefined, { rejectRedirect: true }),
  }) as const;

const why = (failure: unknown) => reason(failure instanceof Error ? failure : new Error(String(failure)));

/**
 * What the core keeps for each credential: only whether one is set. The list route never
 * answers a key or password, so none can be shown here.
 */
function credentialText(integration: Integration): string | null {
  const parts = [
    integration.username !== null && `User ${integration.username}`,
    integration.has_api_key && "API key saved",
    integration.has_password && "Password saved",
  ].filter(Boolean);
  return parts.length > 0 ? parts.join(", ") : null;
}

/** A reset the core refused, or never sent: the pin is unchanged. */
const refused = (failure: unknown) =>
  failure instanceof RequestContractError ||
  (failure instanceof CoreError &&
    failure.status >= 400 &&
    failure.status < 500 &&
    !sentSignedOut(failure));

/**
 * What became of the last reset. `unconfirmed` is a lost or unreadable answer, or a 5xx: the
 * core may have forgotten the pin, so the pin read made after `at` decides.
 */
type Outcome = { kind: "refused"; text: string } | { kind: "unconfirmed"; at: number } | null;

type Pin = ReturnType<typeof useQuery<RouteResponse<"readTlsPin">>>;

function pinText(pin: Pin): string {
  if (pin.isError) return `Certificate state unavailable: ${why(pin.error)}.`;
  if (pin.data?.pinned) {
    return ["Certificate pinned", pin.data.sha256_prefix, dateText(pin.data.pinned_at ?? null)].filter(Boolean).join(" · ");
  }
  return pin.data ? "Not pinned. Test connection to pin." : "Checking the certificate.";
}

function outcomeNote(outcome: Outcome, checking: boolean, pinned: boolean): ReactNode {
  if (outcome?.kind === "refused") return outcome.text;
  if (outcome?.kind !== "unconfirmed") return "";
  if (checking) {
    return (
      <>
        The core didn't confirm the reset.{" "}
        <NextStep here="Checking the current pin." later="look here whether the certificate is still pinned." />
      </>
    );
  }
  return pinned
    ? "The core didn't confirm the reset, and the certificate is still pinned."
    : "The core didn't confirm the reset. The certificate is no longer pinned.";
}

/**
 * One integration's pin and its reset. The reset lives here, not in the dialog, so its
 * outcome survives Cancel or Escape while it is in flight. Every reset reads the pin again
 * once it settles. After an unconfirmed reset, Reset stays off until that read answers.
 */
function usePinReset(integration: Integration, offline: boolean, onDone: () => void) {
  const client = useQueryClient();
  const query = pinQuery(integration.id);
  const pin = useQuery(query);
  const [sending, setSending] = useState(false);
  const [outcome, setOutcome] = useState<Outcome>(null);
  const sendingNow = useRef(false);
  const checking = outcome?.kind === "unconfirmed" && !(pin.isSuccess && pin.dataUpdatedAt >= outcome.at);
  const pinned = pin.data?.pinned === true && !pin.isError;
  const armed = pinned && !sending && !offline && !checking;
  const reset = async () => {
    if (!armed || sendingNow.current) return;
    sendingNow.current = true;
    setSending(true);
    setOutcome(null);
    try {
      await writeCore("resetTlsPin", { id: integration.id });
      client.setQueryData(query.queryKey, { pinned: false });
      onDone();
    } catch (failure) {
      setOutcome(
        refused(failure)
          ? { kind: "refused", text: `The certificate was not reset: ${why(failure)}.` }
          : { kind: "unconfirmed", at: Date.now() },
      );
    } finally {
      sendingNow.current = false;
      setSending(false);
      // Whether or not the dialog is still open, read what the core now holds.
      void client.invalidateQueries({ queryKey: query.queryKey });
    }
  };
  return { pin, pinned, armed, checking, sending, outcome, note: outcomeNote(outcome, checking, pinned), reset, clear: () => setOutcome(null) };
}

type PinReset = ReturnType<typeof usePinReset>;

/** Asks before forgetting the pin. Focus starts on Cancel; only the confirm button sends. */
function ResetDialog({ name, offline, state, onClose }: { name: string; offline: boolean; state: PinReset; onClose: () => void }) {
  const reasonId = useId();
  return (
    <Dialog title={`Reset the certificate for ${name}?`} onClose={onClose}>
      <p>
        Print Partner forgets the pinned certificate. The next Test connection trusts whatever
        certificate answers at this printer's address, so run it only while you are sure the
        printer on your network is this same device.
      </p>
      {offline && <p id={reasonId}>{OFFLINE_REASON}</p>}
      {state.sending && <p role="status">Resetting the certificate.</p>}
      {state.note && <p role="alert" className="pp-field-error">{state.note}</p>}
      <div className="pp-dialog-actions">
        <button type="button" className="pp-button" onClick={onClose}>
          {state.sending || state.outcome ? "Close" : "Cancel"}
        </button>
        {state.pinned && (
          <button
            type="button"
            className="pp-button pp-button-primary"
            aria-disabled={!state.armed || undefined}
            aria-describedby={offline ? reasonId : undefined}
            onClick={() => void state.reset()}
          >
            Reset certificate
          </button>
        )}
      </div>
    </Dialog>
  );
}

/** The certificate a Bambu Test connection pinned, and its deliberate reset. */
function BambuPin({ integration, offline, onMessage }: { integration: Integration; offline: boolean; onMessage: (text: string) => void }) {
  const [confirming, setConfirming] = useState(false);
  const state = usePinReset(integration, offline, () => {
    setConfirming(false);
    onMessage(`Certificate reset for ${integration.name}. The next Test connection pins the certificate the printer shows.`);
  });
  const open = () => {
    if (offline || state.checking) return;
    state.clear();
    setConfirming(true);
  };
  return (
    <span className="pp-fact-detail" data-tls-pin={integration.id}>
      {pinText(state.pin)}
      {state.pin.isError && (
        <button type="button" className="pp-button" onClick={() => void state.pin.refetch()}>
          Check the certificate again
        </button>
      )}
      {state.note && !confirming && <span role="alert">{state.note}</span>}
      {state.pinned && (
        <button type="button" className="pp-button" aria-disabled={offline || state.checking || undefined} onClick={open}>
          Reset certificate
        </button>
      )}
      {confirming && (
        <ResetDialog name={integration.name} offline={offline} state={state} onClose={() => setConfirming(false)} />
      )}
    </span>
  );
}

function Row({ integration, offline, onMessage, onSpoolmanAction, writesBlocked }: {
  integration: Integration;
  offline: boolean;
  onMessage: (text: string) => void;
  onSpoolmanAction: (action: SpoolmanAction) => void;
  writesBlocked: boolean;
}) {
  const credentials = credentialText(integration);
  const missingCredentials = missingIntegrationCredentialText(integration);
  const address = shownAddress(integration.base_url);
  return (
    <div className="pp-fact" data-integration={integration.id} data-kind={integration.kind}>
      <dt>{integration.name}</dt>
      <dd>
        {KIND_NAMES[integration.kind]}, {integration.enabled ? "on" : "off"}
        {address && <span className="pp-fact-detail">{address.text ?? UNSHOWN_ADDRESS}</span>}
        {address?.hidden && <span className="pp-fact-detail">{HIDDEN_NOTE}</span>}
        {credentials && <span className="pp-fact-detail">{credentials}</span>}
        {missingCredentials && (
          <span className="pp-fact-detail" data-credential-status="missing">
            {missingCredentials}
          </span>
        )}
        {integration.kind === "spoolman" && (
          <>
            <span className="pp-fact-detail">
              Spoolman alone owns filament counts. Stock it cannot read shows as unknown, never as zero.
            </span>
            <div className="pp-row-actions">
              <button type="button" className="pp-button" disabled={writesBlocked} aria-label={`Edit ${integration.name}`}
                onClick={() => onSpoolmanAction({ kind: "edit", integration })}>Edit</button>
              <button type="button" className="pp-button" disabled={writesBlocked} aria-label={`Remove ${integration.name}`}
                onClick={() => onSpoolmanAction({ kind: "remove", integration })}>Remove</button>
            </div>
          </>
        )}
        {integration.kind === "bambu" && <BambuPin integration={integration} offline={offline} onMessage={onMessage} />}
      </dd>
    </div>
  );
}

export function IntegrationsSection() {
  const connection = useConnection();
  const offline = connection !== "online";
  const integrations = useQuery(integrationsQuery);
  const client = useQueryClient();
  const [action, setAction] = useState<SpoolmanAction | null>(null);
  const [message, setMessage] = useState("");
  const list = integrations.data?.integrations;
  const anyMissingCredentials = (list ?? []).some(needsCredentialReentry);
  const writesBlocked = offline || integrations.isError || !list;
  const open = (next: SpoolmanAction) => {
    setMessage("");
    setAction(next);
  };
  const done = (text: string) => {
    setMessage(text);
    setAction(null);
  };
  const saved = (result: Integration) => {
    if (!action) return;
    client.setQueryData(integrationsQuery.queryKey, (current: { integrations: Integration[] } | undefined) => {
      if (!current) return current;
      return {
        integrations: action.kind === "add" ? [...current.integrations.filter(({ id }) => id !== result.id), result]
          : action.kind === "remove" ? current.integrations.filter(({ id }) => id !== result.id)
          : current.integrations.map((row) => row.id === result.id ? result : row),
      };
    });
    void client.invalidateQueries({ queryKey: integrationsQuery.queryKey, exact: true });
    const verb = action.kind === "add" ? "Added" : action.kind === "remove" ? "Removed" : "Saved";
    done(`${verb} ${result.name}.`);
  };
  let body: ReactNode;
  if (!list) {
    body = integrations.isError ? null : <p role="status">Loading integrations.</p>;
  } else if (list.length === 0) {
    body = <p>No integrations yet.</p>;
  } else {
    body = (
      <dl className="pp-facts">
        {list.map((integration) => (
          <Row key={integration.id} integration={integration} offline={offline} onMessage={setMessage}
            onSpoolmanAction={open} writesBlocked={writesBlocked} />
        ))}
      </dl>
    );
  }
  return (
    <>
      <p>Saved keys and passwords are never shown here; the core says only whether one is set.</p>
      {connection === "offline" && <p>{OFFLINE_REASON}</p>}
      <div className="pp-screen-actions">
        <button type="button" className="pp-button" disabled={writesBlocked} onClick={() => open({ kind: "add" })}>
          Add Spoolman
        </button>
      </div>
      {message && <p role="status">{message}</p>}
      {integrations.isError && (
        <div role="alert" className="pp-banner" data-kind="error">
          <p>
            {list ? "Could not refresh the integrations, so this list may be out of date" : "Could not load the integrations"}:{" "}
            {why(integrations.error)}
          </p>
          <button type="button" className="pp-button" onClick={() => void integrations.refetch()}>
            Reload integrations
          </button>
        </div>
      )}
      {anyMissingCredentials && (
        <p className="pp-banner" data-kind="attention" role="note">
          Whole-installation backups exclude saved keys, passwords, and webhooks. Restored
          integrations without matching credentials saved on this host need credential re-entry.
        </p>
      )}
      {body}
      {action && <SpoolmanDialog action={action} offline={offline} onClose={() => setAction(null)}
        onSaved={saved} refresh={() => integrations.refetch({ throwOnError: true })} onRecovered={done} />}
    </>
  );
}
