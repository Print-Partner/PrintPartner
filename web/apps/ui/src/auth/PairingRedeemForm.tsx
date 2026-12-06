import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useId, useState, type FormEvent } from "react";
import { useLocation, useNavigate } from "react-router";
import { pairingCode, redeemPairingCode } from "../core/devices";
import { PAIRING_FORMAT, pairingProblem } from "./messages";

const HASH_PREFIX = "#pairing-code=";

/**
 * The code in a `/login#pairing-code=123456` link, read once. The fragment is then replaced
 * so the code leaves the address bar and this history entry; `?next=` and the entry's state
 * stay.
 */
export function usePairingLink(): string | null {
  const location = useLocation();
  const navigate = useNavigate();
  const [code] = useState(() =>
    location.hash.startsWith(HASH_PREFIX) ? pairingCode(location.hash.slice(HASH_PREFIX.length)) : null,
  );
  useEffect(() => {
    if (!location.hash.startsWith(HASH_PREFIX)) return;
    void navigate(
      { pathname: location.pathname, search: location.search },
      { replace: true, state: location.state as unknown },
    );
  }, [location, navigate]);
  return code;
}

/** Pairs this browser with a six-digit code from Settings on a signed-in device. */
export function PairingRedeemForm({ initialCode, next }: { initialCode: string | null; next: string }) {
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const formId = useId();
  const problemId = useId();
  const [open, setOpen] = useState(initialCode !== null);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);

  const onSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (busy) return;
    const form = new FormData(event.currentTarget);
    const code = pairingCode(String(form.get("pairing-code") ?? ""));
    if (!code) {
      setProblem(PAIRING_FORMAT);
      return;
    }
    setBusy(true);
    setProblem(null);
    redeemPairingCode(code, String(form.get("device-name") ?? "").trim())
      .then(async () => {
        // Reads that failed while signed out, and the auth status, start over.
        queryClient.clear();
        await navigate(next, { replace: true });
      })
      .catch((error: unknown) => setProblem(pairingProblem(error)))
      .finally(() => setBusy(false));
  };

  return (
    <div className="pp-auth-form">
      <button type="button" className="pp-button" aria-expanded={open} aria-controls={formId}
        onClick={() => setOpen(!open)}>
        Pair with a 6-digit code
      </button>
      {open && (
        <form id={formId} className="pp-auth-form" aria-label="Pair with a code" onSubmit={onSubmit}>
          <p>In Print Partner on a signed-in device, open Settings, then Sharing and devices, and choose Pair a device.</p>
          <div className="pp-field">
            <label htmlFor={`${formId}-code`}>Pairing code</label>
            <input id={`${formId}-code`} name="pairing-code" inputMode="numeric" autoComplete="one-time-code"
              maxLength={7} required defaultValue={initialCode ?? ""}
              aria-invalid={problem ? true : undefined} aria-describedby={problem ? problemId : undefined} />
          </div>
          <div className="pp-field">
            <label htmlFor={`${formId}-name`}>Device name (optional)</label>
            <input id={`${formId}-name`} name="device-name" maxLength={64} autoComplete="off" />
          </div>
          {problem && (
            <p id={problemId} role="alert" className="pp-auth-problem">
              {problem}
            </p>
          )}
          <button type="submit" className="pp-button pp-button-primary" aria-disabled={busy || undefined}>
            {busy ? "Pairing…" : "Pair this device"}
          </button>
        </form>
      )}
    </div>
  );
}
