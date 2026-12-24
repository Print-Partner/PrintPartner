import type {
  CheckoffResultList,
  FarmPrinterList,
  PrinterCancelReceipt,
} from "@print-partner/rust-client";
import { useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { CoreError, sentSignedOut } from "../core/client";
import { writeCore } from "../core/rust";
import { newKey, reason } from "../core/writes";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import { HoldConfirmButton } from "../frame/HoldConfirmButton";
import { endPress } from "../frame/press";
import * as RadixDialog from "../frame/radixDialog";
import "./cancel-print.css";

type CheckoffResult = CheckoffResultList["results"][number];
type CheckoffUnit = CheckoffResult["units"][number];
type FarmPrinter = FarmPrinterList["printers"][number];
type Execution = FarmPrinter["state"]["execution"];
type IntegrationKind = NonNullable<FarmPrinter["integration"]>["kind"];

/** The print a Cancel button would stop, from what the screen already read. */
export interface CancelTarget {
  printerId: string;
  printerName: string;
  kind: IntegrationKind | null;
  execution: Execution;
  progress: number | null;
  /** The file Checkoff is watching on this printer, with its units; null when none is. */
  job: { filename: string; units: readonly CheckoffUnit[] } | null;
}

/** The newest file Checkoff is watching on this printer, the print a cancel would name. */
export function watchingJob(
  results: readonly CheckoffResult[] | undefined,
  printerId: string,
): CancelTarget["job"] {
  const job = (results ?? [])
    .filter((r) => r.printer_id === printerId && r.state === "watching")
    .sort((a, b) => b.created_at.localeCompare(a.created_at))[0];
  return job ? { filename: job.filename, units: job.units } : null;
}

/** Why this host type has no cancel here, or null when its driver can cancel. */
function hostRefusal(kind: IntegrationKind): string | null {
  switch (kind) {
    case "moonraker":
    case "prusalink":
      return null;
    case "bambu":
      return "Bambu printers are status-only here. Cancel the print on the printer.";
    default:
      return "Print Partner cannot cancel on this type of printer. Cancel the print on the printer.";
  }
}
const NOT_HEARD = new Set<Execution>(["unreachable", "not_set_up", "manual"]);

/** Why Cancel print is off for this printer, or null when it can be asked. */
export function cancelRefusal(target: CancelTarget, offline: boolean): string | null {
  if (offline) return OFFLINE_REASON;
  if (target.execution === "unknown") {
    return "Print Partner does not know this printer's state right now, so it cannot cancel there.";
  }
  if (target.kind === null)
    return "This printer has no host link, so Print Partner cannot cancel on it.";
  const host = hostRefusal(target.kind);
  if (host) return host;
  if (NOT_HEARD.has(target.execution)) {
    return "Print Partner cannot reach this printer, so it cannot cancel there.";
  }
  if (target.execution !== "printing" && target.execution !== "paused") {
    return "Nothing is printing or paused on this printer.";
  }
  if (!target.job) {
    return "Print Partner does not know which file is printing here, so it cannot name the print to cancel.";
  }
  return null;
}

/** Each Part once, with how many of its units the plate holds. */
function unitLines(units: readonly CheckoffUnit[]) {
  const byPart = new Map<number, { name: string; count: number }>();
  for (const u of units) {
    const row = byPart.get(u.part_id);
    if (row) row.count += 1;
    else byPart.set(u.part_id, { name: u.part_filename ?? `Part ${u.part_id}`, count: 1 });
  }
  return [...byPart.entries()].map(([id, { name, count }]) => ({
    id,
    text: `${name}: ${count} ${count === 1 ? "unit" : "units"}`,
  }));
}

function Units({ units }: { units: readonly CheckoffUnit[] | null }) {
  if (units === null) return <>Not recorded</>;
  if (units.length === 0) return <>No Checkoff units are linked to this print.</>;
  return (
    <ul className="pp-cancel-print-units">
      {unitLines(units).map((line) => (
        <li key={line.id}>{line.text}</li>
      ))}
    </ul>
  );
}

export function printedText(seconds: number | null) {
  if (seconds === null) return "Not recorded";
  const minutes = Math.floor(seconds / 60);
  if (minutes < 1) return "Under a minute";
  const h = Math.floor(minutes / 60);
  const m = minutes % 60;
  return h === 0 ? `${m} min` : `${h} h ${m} min`;
}

/** What the last attempt said. `retry` is true when a new hold may succeed. */
type Phase =
  | { kind: "confirm" }
  | { kind: "sending" }
  | { kind: "cancelled"; receipt: PrinterCancelReceipt }
  | { kind: "unknown" }
  | { kind: "refused"; message: string; retry: boolean };

const sent = "Nothing was sent to the printer.";

/** The words for a refusal; only a busy core or a running cancel may clear on a new hold. */
function refusalOf(error: CoreError): Phase {
  const detail = error.detail ?? null;
  switch (error.code) {
    case "cancel_outcome_unknown":
    case "reconciliation_required":
      return { kind: "unknown" };
    case "cancel_in_progress":
      return {
        kind: "refused",
        message: `A cancel is already running on this printer. ${sent} Wait for it, then check the printer.`,
        retry: true,
      };
    case "cancel_busy":
      return {
        kind: "refused",
        message: `Print Partner is busy with other printer work. ${sent} You can hold Cancel print again.`,
        retry: true,
      };
    case "printer_offline":
      return {
        kind: "refused",
        message: `The printer could not be reached. ${sent} It is still printing as far as Print Partner knows.`,
        retry: true,
      };
    case "cancel_job_changed":
    case "printer_not_printing":
      return {
        kind: "refused",
        message: `${detail ?? "The printer is no longer printing this file."} Close this and check the printer.`,
        retry: false,
      };
    case "cancel_rejected":
      return {
        kind: "refused",
        message: `The printer refused the cancel${detail ? `: ${detail}` : "."} It may still be printing.`,
        retry: false,
      };
    default:
      return { kind: "refused", message: `Not cancelled: ${reason(error)}`, retry: false };
  }
}

/**
 * Confirms cancelling the print a printer is running (GRE-2228). An alertdialog that names
 * the file, what has printed and which units it holds, and says it cannot be undone. Focus
 * starts on Keep printing, the safe choice; Cancel print must be held. One hold sends one
 * request with a fresh request_id, and an unknown answer is explained and never resent.
 * The bed-clear state and any undo history are left alone.
 */
function CancelPrintDialog({ target, onClose }: { target: OpenTarget; onClose: () => void }) {
  const client = useQueryClient();
  const [phase, setPhase] = useState<Phase>({ kind: "confirm" });
  const [opener] = useState(() => document.activeElement as HTMLElement | null);
  const keep = useRef<HTMLButtonElement>(null);
  const descId = useId();
  const { job } = target;

  const cancel = async () => {
    setPhase({ kind: "sending" });
    let next: Phase;
    try {
      const receipt = await writeCore(
        "cancelPrinterJob",
        { id: target.printerId },
        { expected_filename: job.filename, request_id: newKey() },
      );
      next = receipt.outcome === "cancelled" ? { kind: "cancelled", receipt } : { kind: "unknown" };
    } catch (error) {
      if (error instanceof CoreError && !sentSignedOut(error)) next = refusalOf(error);
      // No answer to it reached the page: the core may have sent it, so it is not sent again.
      else next = { kind: "unknown" };
    }
    setPhase(next);
    void client.invalidateQueries({ queryKey: ["core", "printers"] });
    void client.invalidateQueries({ queryKey: ["core", "checkoff"] });
  };

  const busy = phase.kind === "sending";
  const finished = phase.kind === "cancelled" || phase.kind === "unknown";
  const canHold = phase.kind === "confirm" || (phase.kind === "refused" && phase.retry);
  const units = phase.kind === "cancelled" ? phase.receipt.affected_units : job.units;
  const printed = phase.kind === "cancelled" ? phase.receipt.printed_seconds : null;
  // Each answer puts other words and buttons under the press or key that asked for it, so what is
  // still held, or a double click, must not close them unread.
  useLayoutEffect(endPress, [phase.kind]);
  // When the held button goes away, focus moves to Keep printing or Close, not the box.
  useEffect(() => {
    if (!canHold) keep.current?.focus();
  }, [canHold]);

  return (
    <RadixDialog.Root open onOpenChange={(open) => !open && !busy && onClose()}>
      <RadixDialog.Portal>
        <RadixDialog.Overlay className="pp-backdrop pp-cancel-print-backdrop">
          <RadixDialog.Content
            role="alertdialog"
            aria-modal="true"
            aria-describedby={descId}
            className="pp-dialog pp-cancel-print"
            onOpenAutoFocus={(event) => {
              event.preventDefault();
              keep.current?.focus();
            }}
            // An alertdialog closes only from its own buttons or Escape.
            onPointerDownOutside={(event) => event.preventDefault()}
            onEscapeKeyDown={(event) => (event.isComposing || busy) && event.preventDefault()}
            onCloseAutoFocus={(event) => {
              event.preventDefault();
              // The trigger may be gone: its row can leave the screen once the print stops.
              if (opener?.isConnected) opener.focus();
            }}
          >
            <RadixDialog.Title className="pp-dialog-title">
              {finished ? "Cancel print" : `Cancel the print on ${target.printerName}?`}
            </RadixDialog.Title>
            <p id={descId}>
              {phase.kind === "cancelled"
                ? `${target.printerName} cancelled ${phase.receipt.filename}.`
                : "Cancelling stops the print now. This can't be undone: the print cannot be resumed, and Undo does not bring it back."}
            </p>
            <dl className="pp-sheet-facts pp-cancel-print-facts">
              <dt>File</dt>
              <dd>{job.filename}</dd>
              <dt>Printed so far</dt>
              <dd>
                {printedText(printed)}
                {printed === null && target.progress !== null && (
                  <span className="pp-fact-detail num">{target.progress}% done</span>
                )}
              </dd>
              <dt>Units on this plate</dt>
              <dd>
                <Units units={units} />
              </dd>
            </dl>
            <div aria-live="polite" className="pp-cancel-print-status">
              {busy && <p role="status">Asking {target.printerName} to cancel.</p>}
              {phase.kind === "cancelled" && (
                <p role="status">
                  Cancelled. There is no Undo. The bed state is unchanged: confirm it is clear on
                  Today before the next print.
                </p>
              )}
              {phase.kind === "unknown" && (
                <p role="alert" className="pp-banner" data-kind="attention">
                  Print Partner could not confirm whether {target.printerName} cancelled the print.
                  It will not send the cancel again. Check the printer itself before you do anything
                  else on it.
                </p>
              )}
              {phase.kind === "refused" && (
                <p role="alert" className="pp-banner" data-kind="error">
                  {phase.message}
                </p>
              )}
            </div>
            <div className="pp-dialog-actions">
              <button
                ref={keep}
                type="button"
                className="pp-button"
                aria-disabled={busy || undefined}
                onClick={() => !busy && onClose()}
              >
                {canHold ? "Keep printing" : "Close"}
              </button>
              {canHold && (
                <HoldConfirmButton onConfirm={() => void cancel()}>Cancel print</HoldConfirmButton>
              )}
            </div>
          </RadixDialog.Content>
        </RadixDialog.Overlay>
      </RadixDialog.Portal>
    </RadixDialog.Root>
  );
}

/** A target with the file it names, copied when Cancel print was pressed. */
type OpenTarget = CancelTarget & { job: NonNullable<CancelTarget["job"]> };

/**
 * Holds the open dialog for a whole screen, so a refresh that moves the printer out of
 * printing, or drops the row or trigger, never closes it while a receipt or warning is
 * shown. `open` copies the target at the press, so its file cannot change while open.
 */
export function useCancelPrint() {
  const [active, setActive] = useState<OpenTarget | null>(null);
  const open = useCallback((target: OpenTarget) => setActive({ ...target }), []);
  const dialog = active && <CancelPrintDialog target={active} onClose={() => setActive(null)} />;
  return { open, dialog };
}

/**
 * The Cancel print trigger. While cancelling is not possible it stays focusable,
 * aria-disabled, with the reason beside it and as its description. Pressing it hands a
 * copy of the target to the screen's `useCancelPrint`.
 */
export function CancelPrintButton({
  target,
  onOpen,
}: {
  target: CancelTarget;
  onOpen: (target: OpenTarget) => void;
}) {
  const offline = useConnection() === "offline";
  const reasonId = useId();
  const refusal = cancelRefusal(target, offline);
  const job = target.job;
  return (
    <span className="pp-mutation pp-cancel-print-trigger">
      <button
        type="button"
        className="pp-button"
        aria-haspopup="dialog"
        aria-label={`Cancel print on ${target.printerName}`}
        aria-disabled={refusal !== null || undefined}
        aria-describedby={refusal ? reasonId : undefined}
        onClick={() => refusal === null && job && onOpen({ ...target, job })}
      >
        Cancel print
      </button>
      {refusal && (
        <span id={reasonId} className="pp-mutation-reason">
          {refusal}
        </span>
      )}
    </span>
  );
}
