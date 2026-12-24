import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { CoreError, requestsEnded, signedOut } from "../core/client";
import { writeCore } from "../core/rust";
import { sendQueueQuery, type QueuedSend } from "../core/sendQueue";
import { reason } from "../core/writes";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import { endPress } from "../frame/press";
import { NextStep } from "../frame/SignedOutBanner";
import { StartConfirm } from "./SendSheet";
import {
  actionsFor,
  sendPrintersQuery,
  uncertain,
  type BuildSend,
  type RowAction,
  type SendPrinter,
} from "./sends";

const LABELS: Readonly<Record<RowAction, string>> = {
  "send-now": "Send now",
  remove: "Remove",
  printed: "It printed",
  "not-printed": "It did not print",
};

/** The queue is read again after a write, but not on a page whose session ended. */
const UNCONFIRMED = (
  <>
    Print Partner could not confirm what the core did.{" "}
    <NextStep
      here="This row shows what the core has. Nothing was sent again."
      later="check the send queue and the printer before you try again."
    />
  </>
);
const MOVED = "This file moved to another printer, so this window sent nothing.";
const GONE = "This file is no longer waiting to be sent, so this window sent nothing.";
const UNREAD =
  "Print Partner could not read this printer's connection, so it sent nothing. Check the printer, then press Send now again.";
const SIGNED_OUT = "You were signed out, so nothing was sent.";
const REMOVED = "This file was removed from the send queue, so this window sent nothing.";
const UNLISTED =
  "The send queue no longer lists this file, so it was removed or sent. This window sent nothing.";
/** What a row says when its start question closed by itself. */
const CLOSED: ReactNode[] = [MOVED, GONE, REMOVED, UNLISTED];
const WAITING = "Waiting for the core's answer.";

/**
 * One write for a row. A 4xx is a refusal with the core's reason; a 5xx or no answer is not.
 * Send now names the row's printer, and the core refuses it when the item is on another one.
 * For a confirmed start it also names the `connection` of the question, and the core refuses it
 * when the printer has another one by now.
 */
async function write(
  item: QueuedSend,
  action: RowAction,
  connection: string | null,
): Promise<ReactNode> {
  const { id, printer_id } = item;
  try {
    if (action === "send-now") await writeCore("sendQueuedNow", { id }, { printer_id, connection });
    else if (action === "remove") await writeCore("removeQueuedSend", { id: item.id });
    else {
      const body = { printed: action === "printed", job_id: item.upload_job_id };
      await writeCore("reconcileQueuedSend", { id: item.id }, body);
    }
    return null;
  } catch (error) {
    if (uncertain(error)) return UNCONFIRMED;
    if (error instanceof CoreError) return reason(error);
    throw error;
  }
}

const whyGone = (item: BuildSend) =>
  item.isGone ? UNLISTED : item.state === "cancelled" ? REMOVED : GONE;

/** What the start confirmation needs about the printer, read fresh. */
type StartTarget = {
  item: QueuedSend;
  printerName: string;
  /** Which machine the question is about. */
  connection: string;
  bedToClear: boolean;
};

/**
 * A row's actions: Send now and Remove for a Not sent or Failed send; "It printed", "It did
 * not print" and Remove for an Outcome unknown one. Each answer is its own labelled button
 * and none is the default, so a mis-tap or Enter never records a history entry. Send now on
 * an "Upload and start print" send reads the printer again and asks first, as the sheet does.
 * That question closes when the item moves to another printer, which it was not about, or can
 * no longer be sent. `onAsk` says whether the row must stay in the list for it, also when the
 * item is removed. Another printer has other buttons, so a press or a focus from before the
 * move does nothing.
 * One write at a time: the buttons stay off until the queue has been read again, and nothing
 * is repeated on its own. Its answer moves the buttons, so a double click ends with it.
 */
export function SendRowActions({
  item,
  onAsk,
}: {
  item: BuildSend;
  onAsk: (isAsked: boolean) => void;
}) {
  const queryClient = useQueryClient();
  const offline = useConnection() === "offline";
  const reasonId = useId();
  const [busy, setBusy] = useState(false);
  const [confirm, setConfirm] = useState<StartTarget | null>(null);
  const [notice, setNotice] = useState<ReactNode>(null);
  const actions = actionsFor(item);
  const moved = confirm?.item.printer_id !== item.printer_id;
  if (confirm && (moved || !actions.includes("send-now"))) {
    setConfirm(null);
    setNotice(moved ? MOVED : whyGone(item));
  }
  const group = useRef<HTMLDivElement>(null);
  /** The button here that has focus. A button that is taken away tells nobody. */
  const focused = useRef<HTMLElement | null>(null);
  /** The row can be out of view by now. Scrolling to it would move it under a finger. */
  const focusRow = () => group.current?.focus({ preventScroll: true });
  useEffect(() => {
    // The question closed by itself, and the button that opened it is gone too.
    if (CLOSED.includes(notice) && document.activeElement === document.body) focusRow();
  }, [notice]);
  useEffect(() => {
    if (!focused.current || focused.current.isConnected) return;
    // Another window sent the file or answered for it, and the row dropped the button.
    focused.current = null;
    if (document.activeElement === document.body) focusRow();
  });

  const run = async (item: QueuedSend, action: RowAction, connection: string | null = null) => {
    const row = group.current ?? undefined;
    setConfirm(null);
    onAsk(false);
    try {
      const answer = await write(item, action, connection);
      endPress(row);
      setNotice(answer);
    } catch (error) {
      setNotice(error instanceof Error ? reason(error) : String(error));
    } finally {
      await queryClient.invalidateQueries({ queryKey: sendQueueQuery.queryKey });
      endPress(row);
      setBusy(false);
    }
  };

  /** A print start needs the printer's current state, not the state from when the tab opened. */
  const askToStart = async () => {
    const row = group.current ?? undefined;
    let printer: SendPrinter | undefined;
    onAsk(true);
    try {
      const read = await queryClient.fetchQuery(sendPrintersQuery);
      printer = read.printers.find((p) => p.id === item.printer_id);
    } catch (error) {
      if (signedOut(error)) {
        endPress(row);
        setBusy(false);
        onAsk(false);
        return setNotice(SIGNED_OUT);
      }
      printer = undefined;
    }
    // The question may be about another printer by now, and then only the row changes.
    endPress(row);
    setBusy(false);
    // Without its connection the start could go to a machine that nobody was asked about.
    if (!printer?.integration) {
      onAsk(false);
      return setNotice(UNREAD);
    }
    setConfirm({
      item,
      printerName: printer.name,
      connection: printer.integration.connection,
      bedToClear: printer.state.display === "bed_to_clear",
    });
  };

  const press = (action: RowAction) => {
    if (busy || offline) return;
    // Such a page can send nothing. What it could not confirm before still stands.
    if (requestsEnded())
      return setNotice((before) => (before === UNCONFIRMED ? before : SIGNED_OUT));
    setBusy(true);
    setNotice(null);
    void (action === "send-now" && item.start ? askToStart() : run(item, action));
  };

  if (actions.length === 0 && !notice) return null;
  const off = busy || offline;
  return (
    <div
      ref={group}
      tabIndex={-1}
      className="pp-row-actions"
      role="group"
      aria-label={`Actions for ${item.filename}`}
      onFocus={({ currentTarget, target }) => {
        // React also reports focus in the question, which takes care of its own.
        focused.current = currentTarget.contains(target) ? target : null;
      }}
      onBlur={() => (focused.current = null)}
    >
      {actions.map((action) => (
        <button
          key={`${item.printer_id} ${action}`}
          type="button"
          className="pp-button"
          onClick={() => press(action)}
          aria-disabled={off || undefined}
          aria-describedby={off ? reasonId : undefined}
        >
          {LABELS[action]}
        </button>
      ))}
      {off && (
        <span id={reasonId} className="pp-mutation-reason">
          {offline ? OFFLINE_REASON : WAITING}
        </span>
      )}
      <p role="status" className="pp-fact-detail">
        {notice}
      </p>
      {confirm && (
        <StartConfirm
          file={confirm.item.filename}
          printerName={confirm.printerName}
          bedToClear={confirm.bedToClear}
          onCancel={() => {
            setConfirm(null);
            onAsk(false);
          }}
          onStart={() => {
            setBusy(true);
            void run(confirm.item, "send-now", confirm.connection);
          }}
        />
      )}
    </div>
  );
}
