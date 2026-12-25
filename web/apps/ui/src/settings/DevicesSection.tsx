import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useId, useMemo, useState } from "react";
import { useNavigate } from "react-router";
import { endSession, SENDS_NOTHING, signOutInDoubt } from "../core/client";
import {
  createPairingCode,
  type Device,
  devicesQuery,
  type PairingCode,
  revokeDevice,
} from "../core/devices";
import { usePlanSaving } from "../core/planSaves";
import { reason, resendable } from "../core/writes";
import { Dialog } from "../frame/Dialog";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import { encodeQr, qrPath } from "./qr";

const SIGN_IN = "/login";
const PROVIDERS: Record<string, string> = { email: "email", github: "GitHub", discord: "Discord" };

const why = (failure: unknown) => reason(failure instanceof Error ? failure : new Error(String(failure)));

function when(iso: string | null): string | null {
  if (!iso) return null;
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  return new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" }).format(date);
}

const deviceName = (device: Device) => device.device_name ?? "Unnamed device";

/** Seconds left until `deadline`, ticking once a second until it reaches zero. */
function useSecondsLeft(deadline: number | null): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (deadline === null) return;
    setNow(Date.now());
    const timer = window.setInterval(() => setNow(Date.now()), 1_000);
    return () => window.clearInterval(timer);
  }, [deadline]);
  return deadline === null ? 0 : Math.max(0, Math.ceil((deadline - now) / 1_000));
}

const countdown = (seconds: number) =>
  `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;

function QrCode({ text }: { text: string }) {
  const matrix = useMemo(() => encodeQr(text), [text]);
  const size = matrix.length + 8;
  return (
    <svg
      viewBox={`0 0 ${size} ${size}`}
      width={192}
      height={192}
      role="img"
      aria-label="QR code for the pairing link"
      shapeRendering="crispEdges"
      data-qr-size={matrix.length}
    >
      <rect width={size} height={size} fill="#ffffff" />
      <path d={qrPath(matrix)} fill="#000000" />
    </svg>
  );
}

async function copy(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

/** The issued code, its countdown, copy buttons and QR code. The code is never logged. */
function IssuedCode({ issued, deadline }: { issued: PairingCode; deadline: number }) {
  const left = useSecondsLeft(deadline);
  const [copied, setCopied] = useState("");
  const copyText = (text: string, what: string) =>
    void copy(text).then((ok) =>
      setCopied(ok ? `${what} copied.` : `Could not copy the ${what.toLowerCase()}. Select it and copy it instead.`),
    );
  if (left === 0) return <p role="status">This pairing code expired. Pair a device to get a new one.</p>;
  return (
    <div data-pairing-code="">
      <dl className="pp-facts">
        <div className="pp-fact">
          <dt>Pairing code</dt>
          <dd>
            <code className="pp-kbd" aria-label={`Pairing code ${issued.code.split("").join(" ")}`}>{issued.code}</code>
            <span className="pp-fact-detail">
              Expires in {countdown(left)}, at {when(issued.expires_at)}. It works once.
            </span>
          </dd>
        </div>
      </dl>
      <p>On the other device, open the pairing link or scan the QR code, or open the sign-in page and enter the code.</p>
      <QrCode text={issued.qr_url} />
      <div className="pp-row-actions">
        <button type="button" className="pp-button" onClick={() => copyText(issued.code, "Code")}>Copy code</button>
        <button type="button" className="pp-button" onClick={() => copyText(issued.qr_url, "Pairing link")}>
          Copy pairing link
        </button>
      </div>
      {copied && <p role="status">{copied}</p>}
    </div>
  );
}

function PairPanel({ offline }: { offline: boolean }) {
  const [issued, setIssued] = useState<{ code: PairingCode; deadline: number } | null>(null);
  const create = useMutation({
    mutationFn: createPairingCode,
    // Count down from this browser's clock so a skewed core clock cannot stretch the code.
    onSuccess: (code) => setIssued({ code, deadline: Date.now() + code.ttl_seconds * 1_000 }),
  });
  return (
    <>
      <div className="pp-screen-actions">
        <button
          type="button"
          className="pp-button"
          disabled={offline || create.isPending}
          onClick={() => create.mutate()}
        >
          {issued ? "New pairing code" : "Pair a device"}
        </button>
      </div>
      {create.isPending && <p role="status">Making a pairing code.</p>}
      {create.isError && (
        <p role="alert" className="pp-field-error">Could not make a pairing code: {why(create.error)}.</p>
      )}
      {issued && <IssuedCode key={issued.code.code} issued={issued.code} deadline={issued.deadline} />}
    </>
  );
}

function DeviceRow({ device, blocked, onRevoke }: { device: Device; blocked: boolean; onRevoke: (device: Device) => void }) {
  const name = deviceName(device);
  const facts = [
    device.paired_at ? `Paired ${when(device.paired_at)}` : device.created_at && `Signed in ${when(device.created_at)}`,
    device.last_seen_at && `Last seen ${when(device.last_seen_at)}`,
    `Session ends ${when(device.expires_at)}`,
  ].filter(Boolean);
  return (
    <div className="pp-fact" data-device={device.id}>
      <dt>
        {name}
        {device.current && <span className="pp-tag">Current device</span>}
      </dt>
      <dd>
        Signed in with {PROVIDERS[device.provider] ?? device.provider}
        <span className="pp-fact-detail">{device.user_agent ?? "Browser not reported"}</span>
        <span className="pp-fact-detail">{facts.join(" · ")}</span>
        <div className="pp-row-actions">
          <button type="button" className="pp-button" disabled={blocked} aria-label={`Revoke ${name}`}
            onClick={() => onRevoke(device)}>
            Revoke
          </button>
        </div>
      </dd>
    </div>
  );
}

function ConfirmSignOut({ busy, problem, onConfirm, onClose }: {
  busy: boolean;
  problem: string | null;
  onConfirm: () => void;
  onClose: () => void;
}) {
  // Signing out drops the Plan cache, and with it an edit the Plan tab still holds.
  const off = usePlanSaving("Revoke");
  const offId = useId();
  return (
    <Dialog title="Revoke this device?" onClose={onClose}>
      <p>This is the device you are using now. Revoking it signs this browser out at once.</p>
      {busy && <p role="status">Revoking this device.</p>}
      {problem && <p role="alert" className="pp-field-error">{problem}</p>}
      {off && !busy && <p id={offId} role="status" className="pp-mutation-reason">{off}</p>}
      <div className="pp-dialog-actions">
        <button type="button" className="pp-button" onClick={onClose}>Cancel</button>
        <button type="button" className="pp-button pp-button-primary"
          aria-disabled={busy || off !== null || undefined}
          aria-describedby={off && !busy ? offId : undefined}
          onClick={() => !busy && off === null && onConfirm()}>
          Revoke and sign out
        </button>
      </div>
    </Dialog>
  );
}

function useRevoke(onRevoked: (device: Device) => void) {
  const client = useQueryClient();
  const navigate = useNavigate();
  return useMutation({
    mutationFn: (device: Device) => {
      const send = () => revokeDevice(device.id);
      return device.current ? endSession(send) : send();
    },
    onSuccess: async (_answer, device) => {
      if (!device.current) {
        onRevoked(device);
        await client.invalidateQueries({ queryKey: devicesQuery.queryKey });
        return;
      }
      // This browser's session is gone: start sign-in over with nothing cached.
      await navigate(SIGN_IN, { replace: true, state: { signedOut: true } });
      client.removeQueries({ predicate: (query) => query.queryKey[0] !== "auth" });
      await client.invalidateQueries({ queryKey: ["auth", "status"] });
    },
  });
}

function notRevoked(error: Error, device: Device): string {
  const stopped = signOutInDoubt();
  // A refusal of the second try to revoke this device does not say what became of the first.
  if (!resendable(error) && !(device.current && stopped)) return `The device was not revoked: ${why(error)}.`;
  return `Whether the device was revoked is not confirmed: ${why(error)}.${stopped ? ` ${SENDS_NOTHING}` : ""}`;
}

/** Settings -> Sharing and devices: pair a new device and revoke signed-in ones. */
export function DevicesSection() {
  const offline = useConnection() !== "online";
  const devices = useQuery(devicesQuery);
  const [message, setMessage] = useState("");
  const [confirming, setConfirming] = useState<Device | null>(null);
  const revoke = useRevoke((device) => setMessage(`Revoked ${deviceName(device)}.`));
  const list = devices.data?.devices;
  const ask = (device: Device) => {
    setMessage("");
    revoke.reset();
    if (device.current) setConfirming(device);
    else revoke.mutate(device);
  };
  const failure = revoke.isError ? notRevoked(revoke.error, revoke.variables) : null;
  return (
    <>
      <p>
        Share on network is off by default and is turned on where Print Partner runs, with its HTTPS
        trust. A paired device signs in to this account with a six-digit code instead of a password.
      </p>
      {offline && <p>{OFFLINE_REASON}</p>}
      <PairPanel offline={offline} />
      <h3>Signed-in devices</h3>
      {message && <p role="status">{message}</p>}
      {failure && !confirming && <p role="alert" className="pp-field-error">{failure}</p>}
      {devices.isError && (
        <div role="alert" className="pp-banner" data-kind="error">
          <p>Could not load the devices: {why(devices.error)}</p>
          <button type="button" className="pp-button" onClick={() => void devices.refetch()}>Reload devices</button>
        </div>
      )}
      {!list && !devices.isError && <p role="status">Loading devices.</p>}
      {list?.length === 0 && <p>No devices are signed in.</p>}
      {list && list.length > 0 && (
        <dl className="pp-facts">
          {list.map((device) => (
            <DeviceRow key={device.id} device={device} blocked={offline || revoke.isPending} onRevoke={ask} />
          ))}
        </dl>
      )}
      {confirming && (
        <ConfirmSignOut busy={revoke.isPending} problem={failure}
          onConfirm={() => revoke.mutate(confirming)} onClose={() => setConfirming(null)} />
      )}
    </>
  );
}
