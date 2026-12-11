import type { SendQueue } from "@print-partner/rust-client";
import { useMutation, useQuery, useQueryClient, type QueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useId, useRef, useState } from "react";
import { CoreError } from "../core/client";
import { writeCore } from "../core/rust";
import { sendQueueQuery, type QueuedSend } from "../core/sendQueue";
import { reason } from "../core/writes";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import { TravelChip } from "../theme/TravelChip";
import "./queue-undo.css";

/**
 * The queue's one Undo step: the last Move, Bulk move, Reorder or Re-queue the core answered
 * with an `undo_token`. It lives in the query cache, so the Farm and Today read the same step
 * without a provider. Only those four queue writes record it; Cancel print never does, so
 * Ctrl+Z can never bring a cancelled print back.
 */
type UndoStep = { token: string; summary: string };
const UNDO_KEY = ["ui", "queue-undo"] as const;

const undoQuery = {
  queryKey: UNDO_KEY,
  queryFn: (): UndoStep | null => null,
  initialData: null,
  staleTime: Infinity,
  gcTime: Infinity,
};

/** Reads the queue again after any queue write, and the Schedule that shows it. */
async function rereadQueue(queryClient: QueryClient) {
  void queryClient.invalidateQueries({ queryKey: ["core", "schedule"] });
  await queryClient.invalidateQueries({ queryKey: sendQueueQuery.queryKey });
}

/** Records the Undo step of a queue write; a null token (nothing changed) clears it. */
export function useRecordUndo() {
  const queryClient = useQueryClient();
  return useCallback(
    (token: string | null | undefined, summary: string) =>
      queryClient.setQueryData(UNDO_KEY, (): UndoStep | null =>
        token ? { token, summary } : null,
      ),
    [queryClient],
  );
}

const UNDO_REFUSED: Record<string, string> = {
  version_changed:
    "Could not undo: the queue changed after that change, so nothing was undone. A send may have started.",
  already_undone: "Could not undo: that change was already undone.",
  not_found: "Could not undo: the core no longer has that change.",
};

/**
 * A polite message that is said again even when it repeats: the region is emptied first and
 * filled on the next tick, because screen readers skip a live region whose text did not change.
 */
function useAnnouncer() {
  const [said, setSaid] = useState("");
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  const say = useCallback((text: string) => {
    clearTimeout(timer.current);
    setSaid("");
    timer.current = setTimeout(() => setSaid(text), 0);
  }, []);
  return [said, say] as const;
}

/** Ctrl+Z belongs to text fields, selects and open dialogs, which have their own undo. */
function ownsUndo(target: EventTarget | null) {
  if (document.querySelector('[role="dialog"], [role="alertdialog"], dialog[open]')) return true;
  if (!(target instanceof HTMLElement)) return false;
  if (target.isContentEditable || target instanceof HTMLTextAreaElement) return true;
  if (target instanceof HTMLSelectElement) return true;
  return (
    target instanceof HTMLInputElement && !["checkbox", "radio", "button"].includes(target.type)
  );
}

/**
 * The live feedback banner for queue writes: the last change with a visible Undo button, and
 * Ctrl+Z / Cmd+Z anywhere outside text fields and dialogs. Offline the button stays focusable
 * with the reason. One polite message per outcome, "Undone: …" on success.
 */
export function QueueUndoBar() {
  const queryClient = useQueryClient();
  const offline = useConnection() === "offline";
  const reasonId = useId();
  const step = useQuery(undoQuery).data;
  const record = useRecordUndo();
  const [said, say] = useAnnouncer();
  const [problem, setProblem] = useState<string | null>(null);
  // A new step makes an older refusal stale.
  const token = step?.token;
  const [shownFor, setShownFor] = useState(token);
  if (token !== shownFor) {
    setShownFor(token);
    if (token) setProblem(null);
  }
  // Set before React re-renders isPending, so a held key or a double click sends one write.
  const inFlight = useRef(false);
  const undo = useMutation({
    mutationFn: ({ token }: UndoStep) => writeCore("undoQueueAction", {}, { undo_token: token }),
    onSuccess: async (queue: SendQueue, done) => {
      record(null, "");
      setProblem(null);
      say(`Undone: ${done.summary}`);
      queryClient.setQueryData(sendQueueQuery.queryKey, queue);
      await rereadQueue(queryClient);
    },
    onError: async (error) => {
      const code = error instanceof CoreError ? error.code : undefined;
      if (code && UNDO_REFUSED[code]) record(null, "");
      setProblem((code && UNDO_REFUSED[code]) || `Could not undo: ${reason(error)}`);
      await rereadQueue(queryClient);
    },
    onSettled: () => {
      inFlight.current = false;
    },
  });
  const run = useRef(() => {});
  run.current = () => {
    if (!step || inFlight.current) return;
    if (offline) return setProblem(OFFLINE_REASON);
    inFlight.current = true;
    undo.mutate(step);
  };
  const hasStep = step !== null;
  useEffect(() => {
    if (!hasStep) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.altKey || event.shiftKey) return;
      if (!(event.ctrlKey || event.metaKey) || event.key.toLowerCase() !== "z") return;
      if (ownsUndo(event.target)) return;
      event.preventDefault();
      if (!event.repeat) run.current();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [hasStep]);

  return (
    <div className="pp-queue-undo" role="group" aria-label="Queue changes">
      {step && (
        <p className="pp-queue-undo-step">
          <span>Last change: {step.summary}</span>
          <button
            type="button"
            className="pp-button"
            aria-keyshortcuts="Control+Z Meta+Z"
            aria-disabled={offline || undo.isPending || undefined}
            aria-describedby={offline ? reasonId : undefined}
            onClick={() => run.current()}
          >
            Undo
          </button>
          <kbd className="pp-kbd">Ctrl+Z</kbd>
          {offline && (
            <span id={reasonId} className="pp-mutation-reason">
              {OFFLINE_REASON}
            </span>
          )}
        </p>
      )}
      {problem && <p role="alert">{problem}</p>}
      <p role="status" aria-live="polite" className="pp-visually-hidden">
        {said}
      </p>
    </div>
  );
}

const REQUEUE_REFUSED: Record<string, string> = {
  version_changed: "the queue changed since it was read. Try again.",
  not_requeueable: "it is queued or sending already.",
  profile_mismatch: "its printer's profile changed, so the file no longer fits it.",
  staged_file_missing: "its file was deleted after the send. Export it again from the Build.",
  printer_unknown: "its printer is no longer configured.",
  not_found: "it is no longer in the queue.",
};

/** Which ended sends can be queued again: sent, failed and removed ones. */
export const requeueable = (item: QueuedSend) =>
  item.state === "done" || item.state === "error" || item.state === "cancelled";

/**
 * Re-queue: queues an ended send again on its own printer as a new queued item. It never
 * clears a bed or sends anything. The answer's undo token becomes the queue's Undo step, a
 * requeue chip shows the plate, and one polite message ends with the undo hint.
 */
export function useRequeue() {
  const queryClient = useQueryClient();
  const offline = useConnection() === "offline";
  const record = useRecordUndo();
  const step = useQuery(undoQuery).data;
  // The chip belongs to its own undo step: it goes when that step is undone or replaced.
  const [chip, setChip] = useState<{
    label: string;
    message: string;
    seq: number;
    token: string | null;
  } | null>(null);
  const seq = useRef(0);
  const [problem, setProblem] = useState<string | null>(null);
  const inFlight = useRef(false);
  const write = useMutation({
    mutationFn: ({ item, version }: { item: QueuedSend; version: number; printer: string }) =>
      writeCore("requeueQueuedSend", { id: item.id }, { expected_version: version }),
    onSuccess: async (receipt, { item, printer }) => {
      const units = receipt.item.unit_count;
      record(receipt.undo_token, `Re-queued ${item.filename} on ${printer}`);
      setProblem(null);
      seq.current += 1;
      setChip({
        seq: seq.current,
        token: receipt.undo_token ?? null,
        label: item.filename,
        message: `${item.filename} re-queued on ${printer} · ${units} ${units === 1 ? "unit" : "units"}. Undo with Ctrl+Z.`,
      });
      await rereadQueue(queryClient);
    },
    onError: async (error, { item }) => {
      const code = error instanceof CoreError ? error.code : undefined;
      const why = (code && REQUEUE_REFUSED[code]) || reason(error);
      setChip(null);
      setProblem(`Could not re-queue ${item.filename}: ${why}`);
      await rereadQueue(queryClient);
    },
    onSettled: () => {
      inFlight.current = false;
    },
  });
  /** Null when the plate can be re-queued now, else why not. */
  const blocked = (version: number | undefined) =>
    offline
      ? OFFLINE_REASON
      : version === undefined
        ? "The core did not report the queue version. Reload the queue."
        : null;
  const requeue = (item: QueuedSend, printer: string, version: number | undefined) => {
    const why = blocked(version);
    if (why) return setProblem(why);
    if (version === undefined || inFlight.current) return;
    inFlight.current = true;
    write.mutate({ item, version, printer });
  };
  const shown = chip && (chip.token === null || chip.token === step?.token) ? chip : null;
  const feedback = (shown || problem) && (
    <div className="pp-queue-requeue">
      {shown && (
        <TravelChip key={shown.seq} kind="requeue" label={shown.label} message={shown.message} />
      )}
      {problem && <p role="alert">{problem}</p>}
    </div>
  );
  return { requeue, blocked, pending: write.isPending, feedback };
}
