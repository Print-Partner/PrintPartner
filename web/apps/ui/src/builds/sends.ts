import {
  routePath,
  routes,
  type FarmPrinterList,
  type QueuedSendReceipt,
  type SendQueue,
  type SendUnitsPreview,
} from "@print-partner/rust-client";
import { CoreError, fetchCore } from "../core/client";
import { ContractError, readCore } from "../core/rust";
import { sendStatus, type QueuedSend } from "../core/sendQueue";
import { lostSend } from "../core/writes";

export type SendPrinter = FarmPrinterList["printers"][number];

/** Sliced files the core takes; anything else is refused before a request. */
export const SLICED = /\.(gcode|gco|bgcode)$/i;


/** The farm read, fresh each time the sheet opens, for each printer's current state. */
export const sendPrintersQuery = {
  queryKey: ["core", "printers", "send-sheet"],
  queryFn: ({ signal }: { signal: AbortSignal }) => readCore("listPrinters", {}, signal),
  staleTime: 0,
} as const;

/** A send in this Build's list. `isGone` when the core no longer lists it, and gives no reason. */
export type BuildSend = QueuedSend & { isGone?: true };

export const buildSendStatus = (item: BuildSend) =>
  item.isGone ? "No longer listed" : sendStatus(item);

/**
 * The send whose start question is open or closed by itself, as the core last listed it, and its
 * place in the list.
 */
export interface AskedSend {
  item: QueuedSend;
  place: number;
}

/**
 * This Build's sends, newest first; removed ones are hidden. `asked` stays all the same, as its row
 * says why the question closed. A full queue drops a removed or sent one at once.
 */
export function buildSends(
  queue: SendQueue,
  build: number,
  asked: AskedSend | null = null,
): BuildSend[] {
  const isAsked = ({ id }: QueuedSend) => id === asked?.item.id;
  const sends: BuildSend[] = queue.items
    .filter((item) => item.profile_id === build && (item.state !== "cancelled" || isAsked(item)))
    .reverse();
  if (asked && !queue.items.some(isAsked)) {
    // One that was seen as sent or removed is still that.
    const hasEnded = asked.item.state === "done" || asked.item.state === "cancelled";
    sends.splice(asked.place, 0, hasEnded ? asked.item : { ...asked.item, isGone: true });
  }
  return sends;
}

/** `asked` as `sends` now has it, or itself when nothing in it changed. */
export function latestAsked(asked: AskedSend | null, sends: BuildSend[]): AskedSend | null {
  const place = sends.findIndex(({ id }) => id === asked?.item.id);
  const item = sends[place];
  if (!asked || !item || item.isGone) return asked;
  return item === asked.item && place === asked.place ? asked : { item, place };
}

/**
 * Whether a failed write's effect is unknown: no answer reached the UI, or the core answered
 * 5xx, which it can do after the write committed. Only a 4xx is a refusal that wrote nothing.
 */
export const uncertain = (error: unknown) =>
  error instanceof Error &&
  (lostSend(error) || (error instanceof CoreError && error.status >= 500));

/** What a row offers: none while a send is in flight or after it is Sent. */
export type RowAction = "send-now" | "remove" | "printed" | "not-printed";

export function actionsFor(item: BuildSend): RowAction[] {
  switch (buildSendStatus(item)) {
    case "Not sent":
    case "Failed":
      return ["send-now", "remove"];
    case "Outcome unknown":
      return ["printed", "not-printed", "remove"];
    default:
      return [];
  }
}

/** Moonraker and PrusaLink printers: the hosts a send can upload to. */
export const sendable = (printer: SendPrinter) =>
  printer.integration?.kind === "moonraker" || printer.integration?.kind === "prusalink";

/**
 * Why "Upload and start print" is not offered for this printer, or null when it is. The
 * route starts a print on an idle printer: Ready, or its last print has finished.
 */
export function startRefusal(printer: SendPrinter): string | null {
  if (printer.state.execution === "idle") return null;
  return `It is ${STATE_WORDS[printer.state.execution]}; a print starts only on a ready printer.`;
}

const STATE_WORDS: Readonly<Record<SendPrinter["state"]["execution"], string>> = {
  printing: "printing",
  paused: "paused",
  idle: "idle",
  failed: "in a failed state",
  unreachable: "unreachable",
  not_set_up: "not set up",
  manual: "not watched",
  unknown: "in an unknown state",
};

/**
 * Add to queue: one multipart form for `printer`, bound to Build `build`. With a preview's
 * `binding` the core links the Checkoff units the file prints, and refuses with 409
 * `send_units_changed` when they are no longer the units that preview showed. Nothing is
 * sent to the printer; Send now does that. The answer is checked against the generated schema.
 */
export async function addSend(
  build: number,
  printer: string,
  file: File,
  start: boolean,
  binding: string | null,
): Promise<QueuedSendReceipt> {
  const path = routePath("addQueuedSend", {});
  const form = new FormData();
  form.set("printer_id", printer);
  form.set("profile_id", String(build));
  form.set("start", String(start));
  form.set("wait_for_idle", String(start));
  if (binding) {
    form.set("link_checkoff", "true");
    form.set("checkoff_binding", binding);
  }
  form.set("file", file, file.name);
  const response = await fetchCore(path, {
    method: "POST",
    headers: { accept: "application/json" },
    body: form,
  });
  const parsed = routes.addQueuedSend.response.safeParse(
    await response.json().catch(() => undefined),
  );
  if (!parsed.success) throw new ContractError(path);
  return parsed.data;
}

/**
 * The Checkoff units Add with `link_checkoff` would link for `file` on Build `build`. The core
 * reads the file's object names; nothing is queued or sent to a printer.
 */
export async function previewSendUnits(
  build: number,
  file: File,
  signal: AbortSignal,
): Promise<SendUnitsPreview> {
  const path = routePath("previewSendUnits", {});
  const form = new FormData();
  form.set("profile_id", String(build));
  form.set("file", file, file.name);
  const init = { method: "POST", headers: { accept: "application/json" }, body: form, signal };
  const response = await fetchCore(path, init, { asks: true });
  const parsed = routes.previewSendUnits.response.safeParse(
    await response.json().catch(() => undefined),
  );
  if (!parsed.success) throw new ContractError(path);
  return parsed.data;
}
