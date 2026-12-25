import type { SendUnitsPreview } from "@print-partner/rust-client";
import { useQuery, useQueryClient, type UseQueryResult } from "@tanstack/react-query";
import { useId, useLayoutEffect, useRef, useState } from "react";
import { CoreError } from "../core/client";
import { ASKS } from "../core/reread";
import { writeCore } from "../core/rust";
import { sendQueueQuery } from "../core/sendQueue";
import { useHere } from "../core/whileHere";
import { reason } from "../core/writes";
import { useConnection } from "../frame/connection";
import { DetailSheet } from "../frame/DetailSheet";
import { HoldConfirmButton } from "../frame/HoldConfirmButton";
import { endPress, STOPS } from "../frame/press";
import { MutationButton } from "../screen/ScreenTemplate";
import { PrinterStatus } from "../status/PrinterStatus";
import {
  addSend,
  previewSendUnits,
  sendable,
  sendPrintersQuery,
  SLICED,
  startRefusal,
  uncertain,
  type SendPrinter,
} from "./sends";

/**
 * What one Send did, for the tab to say once the sheet has closed. `stopping` is for a Send that
 * the user cancelled while Add had no answer, and `stopped` once Add has one or lost it. `id` is
 * the file's entry in the queue, or null when it has none, as far as this page knows.
 */
export type SendOutcome = { file: string } & (
  | { kind: "sent" | "lost" | "stopping" }
  | { kind: "stopped"; id: string | null }
  | { kind: "not-sent"; id: string | null; reason: string }
);

/** How far a Send is: only while Add has no answer can it still be cancelled. */
type Step = "idle" | "adding" | "sending";

type Mode = "upload" | "start";

/**
 * Add, then Send now, for one file. `goOn` runs between the two: false leaves the file in the
 * queue as Not sent. A refusal or an uncertain answer is reported, never retried: the queue is
 * read again and the user decides. `connection` is the one the start question was about, and null
 * for Upload only.
 */
async function send({
  build,
  printer,
  file,
  connection,
  binding,
  goOn,
}: {
  build: number;
  printer: string;
  file: File;
  connection: string | null;
  binding: string | null;
  goOn: () => boolean;
}): Promise<SendOutcome> {
  const { name } = file;
  let id: string;
  try {
    id = (await addSend(build, printer, file, connection !== null, binding)).item.id;
  } catch (error) {
    if (uncertain(error)) return { kind: "lost", file: name };
    throw error;
  }
  if (!goOn()) return { kind: "stopped", file: name, id };
  try {
    await writeCore("sendQueuedNow", { id }, { printer_id: printer, connection });
    return { kind: "sent", file: name };
  } catch (error) {
    if (uncertain(error)) return { kind: "lost", file: name };
    if (error instanceof CoreError)
      return { kind: "not-sent", file: name, id, reason: reason(error) };
    throw error;
  }
}

/** Says how far a Send is, and whether Cancel still stops it. */
function SendStep({ step }: { step: Step }) {
  return (
    <p role="status">
      {step === "adding" &&
        "Adding the file to the send queue. Cancel now, and it stays there as Not sent."}
      {step === "sending" && "Going to the printer. This can no longer be cancelled here."}
    </p>
  );
}

/**
 * The explicit step before any print start, from the sheet or a row. Start print is held to
 * confirm, so a stray tap on a phone starts nothing. `bedToClear` is true when
 * the printer shows Bed to clear: the core shows that for an idle printer whose bed needs
 * clearing or is not confirmed clear, so the operator confirms it first.
 */
export function StartConfirm({
  file,
  printerName,
  bedToClear,
  step = "idle",
  onCancel,
  onStart,
}: {
  file: string;
  printerName: string;
  bedToClear: boolean;
  step?: Step;
  onCancel: () => void;
  onStart: () => void;
}) {
  return (
    <DetailSheet title="Start this print?" onClose={onCancel} stops={step === "adding"}>
      {bedToClear && (
        <p className="pp-banner" data-kind="attention" role="note">
          The bed needs clearing. Clear it before you start this print.
        </p>
      )}
      <p>
        Print Partner uploads <strong>{file}</strong> to <strong>{printerName}</strong> and starts
        the print.
      </p>
      <SendStep step={step} />
      <div className="pp-dialog-actions">
        {step !== "sending" && (
          <button
            type="button"
            className="pp-button"
            {...(step === "adding" && STOPS)}
            onClick={onCancel}
          >
            Cancel
          </button>
        )}
        {step === "idle" ? (
          <HoldConfirmButton onConfirm={onStart}>Start print</HoldConfirmButton>
        ) : (
          <button type="button" className="pp-button pp-button-primary" aria-disabled="true">
            Sending
          </button>
        )}
      </div>
    </DetailSheet>
  );
}

function PrinterField({
  id,
  printers,
  printerId,
  onChange,
}: {
  id: string;
  printers: UseQueryResult<{ printers: SendPrinter[] }>;
  printerId: string;
  onChange: (id: string) => void;
}) {
  const choices = (printers.data?.printers ?? []).filter(sendable);
  const printer = choices.find((p) => p.id === printerId);
  return (
    <div className="pp-field">
      <label htmlFor={id}>Printer</label>
      {printers.isError ? (
        <p role="alert">Could not read the printers: {printers.error.message}</p>
      ) : (
        <select id={id} value={printerId} onChange={(e) => onChange(e.target.value)}>
          <option value="">{printers.data ? "Choose a printer" : "Loading printers"}</option>
          {choices.map((p) => (
            <option key={p.id} value={p.id}>
              {p.name}
            </option>
          ))}
        </select>
      )}
      {printers.data && choices.length === 0 && (
        <p>No Moonraker or PrusaLink printer is set up. Add one in Settings.</p>
      )}
      {printer && <PrinterStatus state={printer.state.display} />}
    </div>
  );
}

function ModeField({
  chosen,
  refusal,
  onChange,
}: {
  chosen: Mode;
  refusal: string | null;
  onChange: (mode: Mode) => void;
}) {
  const reasonId = useId();
  return (
    <fieldset className="pp-field">
      <legend>What happens</legend>
      <label>
        <input
          type="radio"
          name="send-mode"
          checked={chosen === "upload"}
          onChange={() => onChange("upload")}
        />{" "}
        Upload only
      </label>
      <label>
        <input
          type="radio"
          name="send-mode"
          checked={chosen === "start"}
          disabled={!!refusal}
          aria-describedby={refusal ? reasonId : undefined}
          onChange={() => onChange("start")}
        />{" "}
        Upload and start print
      </label>
      {refusal && (
        <p id={reasonId} className="pp-muted">
          Upload and start print is not available: {refusal}
        </p>
      )}
    </fieldset>
  );
}

/** A stable key per chosen File object, so choosing another file starts a new preview. */
const fileKeys = new WeakMap<File, number>();
let nextFileKey = 0;
const fileKey = (file: File) => {
  if (!fileKeys.has(file)) fileKeys.set(file, nextFileKey++);
  return fileKeys.get(file)!;
};

/**
 * The core's preview of the Checkoff units a send of `file` links. It refetches only when
 * Add finds its units changed, and switching files or closing the sheet aborts a preview
 * still in flight.
 *
 * `linked` is the one decision for what the sheet shows and what Add sends: the send links
 * units, bound to the preview's `binding`, only while the latest preview succeeded.
 * `settled` is false while a preview is being read, so Send waits for it.
 */
function useSendUnitsPreview(build: number, file: File | null) {
  const preview = useQuery({
    queryKey: ["core", "send-units-preview", build, file ? fileKey(file) : null],
    queryFn: ({ signal }: { signal: AbortSignal }) => previewSendUnits(build, file!, signal),
    enabled: file !== null,
    retry: false,
    staleTime: Infinity,
    meta: ASKS,
    gcTime: 0,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
  const linked = preview.status === "success" ? preview.data : null;
  const settled = file !== null && !preview.isFetching && (linked !== null || preview.isError);
  return { preview, linked, settled };
}

const UNITS_CHANGED = "send_units_changed";

const NO_GRAMS = "This send links no Checkoff units, so it records no filament grams.";

const FILE_NOTICE: Record<Exclude<SendUnitsPreview["file"], "read">, string> = {
  unsupported:
    "Print Partner cannot read the object names in this binary G-code file: it uses a compression or encoding the core does not decode.",
  unreadable: "This binary G-code file is damaged, so Print Partner cannot read its object names.",
  too_many_objects:
    "This file names more than 10,000 objects, so Print Partner does not match them.",
  too_many_units:
    "This file prints more units than one send can link (at most 1,000 units, with their names).",
};

/** The Checkoff units the send links, as `linked` (the latest successful preview) says. */
function UnitsField({
  preview,
  linked,
}: {
  preview: UseQueryResult<SendUnitsPreview>;
  linked: SendUnitsPreview | null;
}) {
  let body;
  if (preview.isError) {
    body = (
      <p role="alert">
        Could not match this file to the Build's Checkoff units: {reason(preview.error)}. {NO_GRAMS}
      </p>
    );
  } else if (!linked) {
    body = <p className="pp-muted">Reading the objects in this file.</p>;
  } else if (linked.file !== "read") {
    body = (
      <p role="note">
        {FILE_NOTICE[linked.file]} {NO_GRAMS}
      </p>
    );
  } else if (linked.unit_count === 0) {
    body = <p>No object in this file matches a unit still to print. {NO_GRAMS}</p>;
  } else {
    body = (
      <ul>
        {linked.parts.map(({ part_id: id, filename, count }) => (
          <li key={id}>
            {filename} × {count}
          </li>
        ))}
      </ul>
    );
  }
  return (
    <fieldset className="pp-field">
      <legend>Checkoff units</legend>
      {body}
      {linked && linked.unmatched.length > 0 && (
        <p className="pp-muted">Not matched to a unit: {linked.unmatched.join(", ")}</p>
      )}
    </fieldset>
  );
}

function FileField({
  file,
  problem,
  onChange,
}: {
  file: File | null;
  problem: string | null;
  onChange: (file: File | null) => void;
}) {
  const picker = useRef<HTMLInputElement>(null);
  const filename = useId();
  return (
    <div className="pp-row-actions">
      <input
        ref={picker}
        hidden
        aria-label="Sliced file"
        type="file"
        accept=".gcode,.gco,.bgcode"
        onChange={(event) => {
          onChange(event.currentTarget.files?.[0] ?? null);
          event.currentTarget.value = "";
        }}
      />
      <button
        type="button"
        className="pp-button"
        aria-describedby={filename}
        onClick={() => picker.current?.click()}
      >
        {file ? "Change sliced file" : "Choose sliced file"}
      </button>
      <span id={filename} aria-live="polite" className="pp-digest">
        {file?.name ?? "No file chosen"}
      </span>
      {problem && <p role="alert">{problem}</p>}
    </div>
  );
}

/**
 * "Send a file": choose a sliced file, a printer and upload-only or upload-and-start. Taking the
 * sheet away before Add answers, by any way to close it or by leaving the screen, cancels the
 * Send. `onOutcome` can come after that.
 */
export function SendSheet({
  build,
  onClose,
  onOutcome,
}: {
  build: number;
  onClose: () => void;
  onOutcome: (outcome: SendOutcome) => void;
}) {
  const queryClient = useQueryClient();
  const printers = useQuery(sendPrintersQuery);
  const [file, setFile] = useState<File | null>(null);
  const [printerId, setPrinterId] = useState("");
  // Upload only is selected every time the sheet opens.
  const [mode, setMode] = useState<Mode>("upload");
  /** The machine the start question is about, as it was when that opened, while it is open. */
  const [confirming, setConfirming] = useState<{ printerName: string; connection: string } | null>(
    null,
  );
  const here = useHere();
  const [step, setStep] = useState<Step>("idle");
  /** The same, for a press that comes before the page shows it. */
  const now = useRef<Step | "cancelled">("idle");
  /** What that Send sends: another file can be chosen by then. */
  const sending = useRef("");
  const goTo = (next: Step) => {
    now.current = next;
    setStep(next);
  };
  // Cancel goes away or changes what it does, so a press that began before that does nothing. While
  // Add has no answer it stops the Send, and then any press on it is to count.
  useLayoutEffect(() => {
    if (step !== "adding") endPress();
  }, [step]);
  const [problem, setProblem] = useState<{ file: string; why: string } | null>(null);
  const printerFieldId = useId();
  const offline = useConnection() === "offline";

  const printer = printers.data?.printers.filter(sendable).find((p) => p.id === printerId);
  const fileProblem =
    file && !SLICED.test(file.name)
      ? "Only .gcode, .gco and .bgcode files can be sent to a printer."
      : null;
  const sliced = fileProblem ? null : file;
  const { preview, linked, settled } = useSendUnitsPreview(build, sliced);
  const refusal = printer ? startRefusal(printer) : null;
  // A printer that cannot start a print gets Upload only, whatever was chosen before.
  const chosen: Mode = refusal ? "upload" : mode;
  const ready = Boolean(printer) && settled && step === "idle";

  const run = async (connection: string | null) => {
    if (!file || !printer || now.current !== "idle") return;
    goTo("adding");
    sending.current = file.name;
    setProblem(null);
    const isWanted = () => here.current && now.current !== "cancelled";
    let isOut = false;
    const goOn = () => {
      if (!isWanted()) return false;
      isOut = true;
      goTo("sending");
      return true;
    };
    try {
      const binding = linked?.binding ?? null;
      const outcome = await send({ build, printer: printer.id, file, connection, binding, goOn });
      // A lost answer to Add, when Send now never went out, leaves no doubt about the printer.
      const isStopped = outcome.kind === "lost" && !isOut && !isWanted();
      onOutcome(isStopped ? { kind: "stopped", file: file.name, id: null } : outcome);
      if (isWanted()) onClose();
    } catch (error) {
      const why = error instanceof Error ? reason(error) : String(error);
      if (!isWanted())
        return onOutcome({ kind: "not-sent", file: file.name, id: null, reason: why });
      // Add was refused: nothing is queued, so the sheet stays open with the reason.
      setProblem({ file: file.name, why });
      setConfirming(null);
      // The Build's units changed since the preview: read it again before another Send.
      if (error instanceof CoreError && error.code === UNITS_CHANGED) void preview.refetch();
    } finally {
      goTo("idle");
      void queryClient.invalidateQueries({ queryKey: sendQueueQuery.queryKey });
    }
  };

  const press = () => {
    if (chosen === "upload") void run(null);
    else if (printer?.integration)
      setConfirming({ printerName: printer.name, connection: printer.integration.connection });
  };

  const close = () => {
    if (now.current === "adding") {
      now.current = "cancelled";
      onOutcome({ kind: "stopping", file: sending.current });
    }
    onClose();
  };

  if (confirming && file && printer) {
    return (
      <StartConfirm
        file={file.name}
        printerName={confirming.printerName}
        bedToClear={printer.state.display === "bed_to_clear"}
        step={step}
        onCancel={() => (now.current === "idle" ? setConfirming(null) : close())}
        onStart={() => void run(confirming.connection)}
      />
    );
  }
  return (
    <DetailSheet title="Send a file" onClose={close} stops={step === "adding"}>
      <FileField file={file} problem={fileProblem} onChange={setFile} />
      {sliced && <UnitsField preview={preview} linked={linked} />}
      <PrinterField
        id={printerFieldId}
        printers={printers}
        printerId={printerId}
        onChange={setPrinterId}
      />
      <ModeField chosen={chosen} refusal={refusal} onChange={setMode} />
      {problem && (
        <p role="alert" className="pp-banner" data-kind="error">
          {problem.file} was not sent: {problem.why}
        </p>
      )}
      <SendStep step={step} />
      <div className="pp-dialog-actions">
        {step !== "sending" && (
          <button
            type="button"
            className="pp-button"
            {...(step === "adding" && STOPS)}
            onClick={close}
          >
            Cancel
          </button>
        )}
        {ready || offline ? (
          <MutationButton
            primary
            onClick={press}
          >
            Send
          </MutationButton>
        ) : (
          <button type="button" className="pp-button pp-button-primary" aria-disabled="true">
            {step === "idle" ? "Send" : "Sending"}
          </button>
        )}
      </div>
    </DetailSheet>
  );
}
