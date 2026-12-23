import type { SendQueue } from "@print-partner/rust-client";
import {
  useIsMutating,
  useMutation,
  useQuery,
  useQueryClient,
  type QueryClient,
} from "@tanstack/react-query";
import {
  useCallback,
  useEffect,
  useId,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent,
} from "react";
import { CoreError } from "../core/client";
import { writeCore } from "../core/rust";
import { sendQueueQuery, type QueuedSend } from "../core/sendQueue";
import { reason } from "../core/writes";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import { TravelChip } from "../theme/TravelChip";
import "./queue-undo.css";

type UndoableWrite = "move" | "reorder" | "re-queue";
/** `version` is the queue version the write produced: any later change to the queue spends it. */
type UndoStep = { token: string; summary: string; write: UndoableWrite; version: number };
/** What the core answers a queue write: the new version, and the token that undoes it. */
export type UndoReceipt = { undo_token?: string | null; version: number };
/**
 * The last queue write and its Undo step. `id` changes with every write and every Undo, and
 * `version` is the newest version a write answered. `doubted` is when the queue read that a
 * farm log undo may have outdated was made: the step is not offered until a later one.
 */
type LastWrite = { id: number; step: UndoStep | null; version: number; doubted: number | null };
const UNDO_KEY = ["ui", "queue-undo"] as const;
const NO_WRITE: LastWrite = { id: 0, step: null, version: 0, doubted: null };

const undoQuery = {
  queryKey: UNDO_KEY,
  queryFn: () => NO_WRITE,
  initialData: NO_WRITE,
  staleTime: Infinity,
  gcTime: Infinity,
};

type QueueRead = { data?: SendQueue; dataUpdatedAt: number };
const inDoubt = ({ doubted }: LastWrite, read: QueueRead) =>
  doubted !== null && read.dataUpdatedAt <= doubted;

/** The step, unless the queue has changed since it or may have. */
const offered = (last: LastWrite, read: QueueRead) =>
  last.step === null || inDoubt(last, read) || (read.data?.version ?? 0) > last.step.version
    ? null
    : last.step;

/** The last write, with its Undo step only while it is offered. Reads the queue to settle a doubt. */
function useLastWrite(): LastWrite {
  const last = useQuery(undoQuery).data;
  const { data, dataUpdatedAt } = useQuery({
    ...sendQueueQuery,
    enabled: ({ state }) => last.step !== null && inDoubt(last, state),
  });
  return { ...last, step: offered(last, { data, dataUpdatedAt }) };
}

const readState = (queryClient: QueryClient): QueueRead =>
  queryClient.getQueryState<SendQueue>(sendQueueQuery.queryKey) ?? { dataUpdatedAt: 0 };

/** After an undo outside the Undo bar: offers no held step until the queue is read again. */
export function doubtUndo(queryClient: QueryClient) {
  const doubted = readState(queryClient).dataUpdatedAt;
  queryClient.setQueryData<LastWrite>(UNDO_KEY, (last = NO_WRITE) => ({ ...last, doubted }));
}

async function rereadQueue(queryClient: QueryClient) {
  void queryClient.invalidateQueries({ queryKey: ["core", "schedule"] });
  await queryClient.invalidateQueries({ queryKey: sendQueueQuery.queryKey });
}

/**
 * Records a queue write and its Undo step, and returns the write's id and the token Undo now
 * offers. A null token (nothing changed) leaves no step. An answer that arrives after a newer
 * write's records nothing and returns null.
 */
export function useRecordUndo() {
  const queryClient = useQueryClient();
  return useCallback(
    (write: UndoableWrite, receipt: UndoReceipt, summary: string) => {
      const { undo_token: token, version } = receipt;
      const last = queryClient.getQueryData<LastWrite>(UNDO_KEY) ?? NO_WRITE;
      if (version < last.version) return null;
      const step = token ? { token, summary, write, version } : null;
      const now = { ...last, id: last.id + 1, step, version };
      queryClient.setQueryData<LastWrite>(UNDO_KEY, now);
      return { id: now.id, token: offered(now, readState(queryClient))?.token ?? null };
    },
    [queryClient],
  );
}

/**
 * Button handlers that run `action` once per press. The second click of a double click and the
 * repeats of a held Enter do nothing: the first write can settle between them, so a pending
 * flag alone lets them through as more writes.
 */
export const oncePerPress = (action: () => void) => ({
  onClick: (event: MouseEvent) => {
    if (event.detail <= 1) action();
  },
  onKeyDown: (event: ReactKeyboardEvent) => {
    if (event.key === "Enter" && event.repeat) event.preventDefault();
  },
});

export const isRequeueKey = (event: {
  key: string;
  ctrlKey: boolean;
  metaKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
}) =>
  event.key.toLowerCase() === "q" &&
  !(event.ctrlKey || event.metaKey || event.altKey || event.shiftKey);

const UNDO_REFUSED: Record<string, string> = {
  version_changed:
    "Could not undo: the queue changed after that change, so nothing was undone. A send may have started.",
  already_undone: "Could not undo: that change was already undone.",
  not_found: "Could not undo: the core no longer has that change.",
};

/**
 * The content of a polite live region, and a way to set it. Each message is a new element:
 * screen readers skip a region whose text did not change, but announce an added node.
 */
export function useAnnouncer() {
  const [said, setSaid] = useState({ id: 0, text: "" });
  const say = useCallback((text: string) => setSaid((last) => ({ id: last.id + 1, text })), []);
  return [<span key={said.id}>{said.text}</span>, say] as const;
}

function ownsUndo(target: EventTarget | null) {
  if (document.querySelector('[role="dialog"], [role="alertdialog"], dialog[open]')) return true;
  if (!(target instanceof HTMLElement)) return false;
  if (target.isContentEditable || target instanceof HTMLTextAreaElement) return true;
  if (target instanceof HTMLSelectElement) return true;
  return (
    target instanceof HTMLInputElement && !["checkbox", "radio", "button"].includes(target.type)
  );
}

/** What takes focus when Undo goes: a queue row, a row's action, or the bar itself. */
const nextControl = (bar: HTMLElement | null) =>
  bar?.parentElement?.querySelector<HTMLElement>('tr[tabindex="0"]') ??
  bar?.parentElement?.querySelector<HTMLElement>('[aria-keyshortcuts="Q"], a[href]') ??
  bar;

const UNDO_MUTATION = ["queue-undo"] as const;

/**
 * The live feedback banner for queue writes: the last change with a visible Undo button, and
 * Ctrl+Z / Cmd+Z anywhere outside text fields and dialogs. Offline the button stays focusable
 * with the reason. One polite message per outcome, "Undone: …" on success.
 */
export function QueueUndoBar() {
  const queryClient = useQueryClient();
  const offline = useConnection() === "offline";
  const reasonId = useId();
  const { step } = useLastWrite();
  const [said, say] = useAnnouncer();
  const [problem, setProblem] = useState<string | null>(null);
  const token = step?.token;
  const [shownFor, setShownFor] = useState(token);
  if (token !== shownFor) {
    setShownFor(token);
    if (token) setProblem(null);
  }
  if (!offline && problem === OFFLINE_REASON) setProblem(null);
  const bar = useRef<HTMLDivElement>(null);
  const refocus = useRef(false);
  /** Notes, as the button goes, whether it had focus. */
  const button = useCallback((shown: HTMLButtonElement | null) => {
    if (!shown) return;
    return () => {
      refocus.current = document.activeElement === shown;
    };
  }, []);
  /** Clears `sent` once spent; false when a later write already replaced or cleared it. */
  const consume = (sent: UndoStep, spent: boolean) => {
    const now = queryClient.getQueryData<LastWrite>(UNDO_KEY);
    if (now?.step?.token !== sent.token) return false;
    if (spent)
      queryClient.setQueryData<LastWrite>(UNDO_KEY, { ...now, id: now.id + 1, step: null });
    return true;
  };
  // Farm and Today each mount a bar, so an Undo sent from one counts for the other.
  const pending = useIsMutating({ mutationKey: UNDO_MUTATION }) > 0;
  const undo = useMutation({
    mutationKey: UNDO_MUTATION,
    mutationFn: ({ token }: UndoStep) => writeCore("undoQueueAction", {}, { undo_token: token }),
    onSuccess: async (queue: SendQueue, done) => {
      // A read that settled first can hold a newer queue than this answer.
      queryClient.setQueryData<SendQueue>(sendQueueQuery.queryKey, (held) =>
        (held?.version ?? -1) > (queue.version ?? -1) ? held : queue,
      );
      if (consume(done, true)) setProblem(null);
      say(`Undone: ${done.summary}`);
      await rereadQueue(queryClient);
    },
    onError: async (error, failed) => {
      const refusal = error instanceof CoreError ? UNDO_REFUSED[error.code ?? ""] : undefined;
      if (consume(failed, refusal !== undefined))
        setProblem(refusal ?? `Could not undo: ${reason(error)}`);
      await rereadQueue(queryClient);
    },
  });
  useEffect(() => {
    if (token || !refocus.current) return;
    refocus.current = false;
    if (document.activeElement === document.body) nextControl(bar.current)?.focus();
  }, [token]);
  const run = useRef(() => {});
  run.current = () => {
    if (!step || queryClient.isMutating({ mutationKey: UNDO_MUTATION }) > 0) return;
    if (offline) return setProblem(OFFLINE_REASON);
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
    <div ref={bar} className="pp-queue-undo" role="group" aria-label="Queue changes" tabIndex={-1}>
      {step && (
        <p className="pp-queue-undo-step">
          <span>Last change: {step.summary}</span>
          <button
            ref={button}
            type="button"
            className="pp-button"
            aria-keyshortcuts="Control+Z Meta+Z"
            aria-disabled={offline || pending || undefined}
            aria-describedby={offline ? reasonId : undefined}
            {...oncePerPress(() => run.current())}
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

const NO_VERSION = "The core did not report the queue version. Reload the queue.";

/** Which ended sends can be queued again: sent, failed and removed ones. */
export const requeueable = (item: QueuedSend) =>
  item.state === "done" || item.state === "error" || item.state === "cancelled";

/**
 * Re-queue: queues an ended send again on its own printer as a new queued item. It never
 * clears a bed or sends anything. The answer's undo token becomes the queue's Undo step. A
 * requeue chip shows the plate until the next queue write or Undo, or until its step is spent,
 * and its one polite message ends with the undo hint only when Undo would undo it.
 */
export function useRequeue() {
  const queryClient = useQueryClient();
  const offline = useConnection() === "offline";
  const record = useRecordUndo();
  const last = useLastWrite();
  /** `write` is the id of the re-queue it shows, and `token` the undo its message offers. */
  const [chip, setChip] = useState<{
    write: number;
    token: string | null;
    label: string;
    message: string;
  } | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const known = useQuery({ ...sendQueueQuery, enabled: false }).data?.version !== undefined;
  if ((!offline && problem === OFFLINE_REASON) || (known && problem === NO_VERSION))
    setProblem(null);
  const sending = useRef(false);
  const write = useMutation({
    mutationFn: ({ item, version }: { item: QueuedSend; version: number; printer: string }) =>
      writeCore("requeueQueuedSend", { id: item.id }, { expected_version: version }),
    onSuccess: async (receipt, { item, printer }) => {
      const units = receipt.item.unit_count;
      setProblem(null);
      const recorded = record("re-queue", receipt, `Re-queued ${item.filename} on ${printer}`);
      if (recorded)
        setChip({
          write: recorded.id,
          token: recorded.token,
          label: item.filename,
          message: `${item.filename} re-queued on ${printer} · ${units} ${units === 1 ? "unit" : "units"}.${recorded.token ? " Undo with Ctrl+Z." : ""}`,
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
      sending.current = false;
    },
  });
  const blocked = (version: number | undefined) =>
    offline ? OFFLINE_REASON : version === undefined ? NO_VERSION : null;
  const requeue = (item: QueuedSend, printer: string, version: number | undefined) => {
    const why = blocked(version);
    if (why) return setProblem(why);
    if (version === undefined || sending.current) return;
    sending.current = true;
    write.mutate({ item, version, printer });
  };
  const shown =
    chip?.write === last.id && (!chip.token || chip.token === last.step?.token) ? chip : null;
  const feedback = (shown || problem) && (
    <div className="pp-queue-requeue">
      {shown && (
        <TravelChip key={shown.write} kind="requeue" label={shown.label} message={shown.message} />
      )}
      {problem && <p role="alert">{problem}</p>}
    </div>
  );
  return { requeue, blocked, pending: write.isPending, feedback };
}
