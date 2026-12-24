import type { SendQueue } from "@print-partner/rust-client";
import {
  useMutation,
  useMutationState,
  useQuery,
  useQueryClient,
  type Mutation,
  type QueryClient,
} from "@tanstack/react-query";
import {
  useCallback,
  useEffect,
  useId,
  useRef,
  useState,
  type ComponentProps,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent,
  type PointerEvent as ReactPointerEvent,
} from "react";
import { CoreError } from "../core/client";
import { writeCore } from "../core/rust";
import { sendQueueQuery, type QueuedSend } from "../core/sendQueue";
import { reason, resendable } from "../core/writes";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import { TravelChip } from "../theme/TravelChip";
import "./queue-undo.css";

type UndoableWrite = "move" | "reorder" | "re-queue" | "reflow";
type UndoStep = { token: string; summary: string; write: UndoableWrite };
/** What the core answers a queue write: the queue's new version, and the token that undoes it. */
export type UndoReceipt = { undo_token?: string | null; version: number };
/**
 * The last queue write and its Undo step. `id` changes with every write and every Undo.
 * `version` is that write's, and `spent` lists the tokens the farm log says are used up.
 * `doubtedAt` is when another change may have followed it that this app has no answer about.
 * `lostAfter` is the newest version that a change with a lost answer was sent for. Such a change
 * can have followed any write up to that version.
 */
type LastWrite = {
  id: number;
  step: UndoStep | null;
  version: number;
  spent: readonly string[];
  doubtedAt: number | null;
  lostAfter: number;
};
const UNDO_KEY = ["ui", "queue-undo"] as const;
const NO_WRITE: LastWrite = {
  id: 0,
  step: null,
  version: 0,
  spent: [],
  doubtedAt: null,
  lostAfter: -1,
};

const undoQuery = {
  queryKey: UNDO_KEY,
  queryFn: () => NO_WRITE,
  initialData: NO_WRITE,
  staleTime: Infinity,
  gcTime: Infinity,
};

/** Reads the queue again for the screens that show it. */
export async function rereadQueue(queryClient: QueryClient) {
  const reread = async (queryKey: readonly string[]) => {
    // Invalidating joins a first read still in flight, which can answer with the queue as it was
    // before the write.
    await queryClient.cancelQueries({ queryKey, predicate: ({ state }) => !state.data });
    await queryClient.invalidateQueries({ queryKey });
  };
  void reread(["core", "schedule"]);
  await reread(sendQueueQuery.queryKey);
}

const lastWrite = (queryClient: QueryClient) =>
  queryClient.getQueryData<LastWrite>(UNDO_KEY) ?? NO_WRITE;

function setLastWrite(queryClient: QueryClient, change: Partial<LastWrite>) {
  const last = lastWrite(queryClient);
  const next: LastWrite = { ...last, step: null, doubtedAt: null, ...change, id: last.id + 1 };
  return queryClient.setQueryData<LastWrite>(UNDO_KEY, next)!;
}

/**
 * Marks tokens the farm log says can never undo anything again: no step offers them. Another
 * change's step and message stay as they are.
 */
export function spendUndo(queryClient: QueryClient, tokens: readonly string[]) {
  const last = lastWrite(queryClient);
  const fresh = tokens.filter((token) => !last.spent.includes(token));
  if (fresh.length === 0) return;
  const spent = [...last.spent, ...fresh];
  if (last.step && fresh.includes(last.step.token)) setLastWrite(queryClient, { spent });
  else queryClient.setQueryData<LastWrite>(UNDO_KEY, { ...last, spent });
}

/** Which queue write was the last. It changes with every write and every Undo. */
export const useLastWriteId = () => useQuery(undoQuery).data.id;
export const lastWriteId = (queryClient: QueryClient) => lastWrite(queryClient).id;

/**
 * The step that Undo may offer: none once a queue read, on any screen, is newer than the version
 * the write left, as the core then refuses its token. A read from before the write says nothing
 * about it. After a doubt it takes a read since then that shows the write is still the last.
 */
function offeredStep(
  { step, version, doubtedAt }: LastWrite,
  queue: { data: SendQueue | undefined; dataUpdatedAt: number } | undefined,
) {
  if (doubtedAt === null) return (queue?.data?.version ?? 0) <= version ? step : null;
  if (!queue || queue.dataUpdatedAt < doubtedAt) return null;
  return (queue.data?.version ?? Infinity) <= version ? step : null;
}

/**
 * What every queue change keeps as its mutation variables. The core makes a change only at the
 * version it was sent for, so one sent before the last write can no longer follow that.
 */
export type SentAt = { sentAt: number };

/** Starts the mutation key of a queue change that Undo waits for: it may be the next last one. */
export const QUEUE_CHANGE = ["queue-change"] as const;

const sentAtOf = (change: Mutation) =>
  (change.state.variables as Partial<SentAt> | undefined)?.sentAt ?? Infinity;

/**
 * Holds back the Undo of the last write, if a change sent at `sentAt` may have followed it, until
 * a queue read shows whether one did. Reads the queue even when no screen on the page does.
 */
export async function doubtUndo(queryClient: QueryClient, sentAt: number) {
  const { step, version } = lastWrite(queryClient);
  if (step === null || version > sentAt) return;
  setLastWrite(queryClient, { step, doubtedAt: Date.now() });
  const queue = queryClient.getQueryCache().find({ queryKey: sendQueueQuery.queryKey });
  if (queue?.isActive()) return;
  await queryClient.cancelQueries({ queryKey: sendQueueQuery.queryKey });
  await queryClient.prefetchQuery({ ...sendQueueQuery, staleTime: 0 });
}

/**
 * The answer to a change sent at `sentAt` was lost, so it may have followed any write up to then:
 * offers no Undo for those, also when the answer to one of them has yet to come.
 */
export function forgetUndo(queryClient: QueryClient, sentAt: number) {
  const last = lastWrite(queryClient);
  const lostAfter = Math.max(last.lostAfter, sentAt);
  if (last.version <= sentAt) setLastWrite(queryClient, { lostAfter });
  else queryClient.setQueryData<LastWrite>(UNDO_KEY, { ...last, lostAfter });
}

/** What to say when nothing tells whether a queue change was made: `may` is what may be so. */
export const noAnswer = (may: string, error: Error) =>
  `${error instanceof CoreError ? "The core could not confirm the change" : "The core's answer did not arrive"}, so ${may}. Check the queue before you try again. ${reason(error)}`;

/**
 * Sends one queue change at a time. Undo waits for its answer, and once that is lost it offers no
 * earlier change: this one may be the last. `pending` lasts until the queue has been read again,
 * as the next change names the version it was read at; `onAnswer` gets that read as `reread`.
 */
export function useQueueChange<Sent, Receipt>({
  name,
  send,
  onAnswer,
  onFail,
  rereadRefused = false,
}: {
  name: UndoableWrite;
  send: (sent: Sent) => Promise<Receipt>;
  onAnswer: (receipt: Receipt, sent: Sent, reread: Promise<void>) => void;
  /** `lost` when the change may have been made. */
  onFail?: (error: Error, sent: Sent, lost: boolean) => void;
  /** Reads the queue again after a refusal too. */
  rereadRefused?: boolean;
}) {
  const queryClient = useQueryClient();
  const running = useRef(false);
  const [rereading, setRereading] = useState(false);
  const reread = async () => {
    setRereading(true);
    await rereadQueue(queryClient);
    running.current = false;
    setRereading(false);
  };
  const change = useMutation({
    mutationKey: [...QUEUE_CHANGE, name],
    mutationFn: ({ sent }: { sent: Sent } & SentAt) => send(sent),
    onSuccess: (receipt, { sent }) => onAnswer(receipt, sent, reread()),
    onError: (error, { sent, sentAt }) => {
      const lost = resendable(error);
      if (lost) forgetUndo(queryClient, sentAt);
      onFail?.(error, sent, lost);
      if (lost || rereadRefused) void reread();
      else running.current = false;
    },
  });
  return {
    pending: change.isPending || rereading,
    error: change.error,
    /** `sentAt` is the queue version that `sent` names. */
    change: (sent: Sent, sentAt: number) => {
      if (running.current) return;
      running.current = true;
      change.mutate({ sent, sentAt });
    },
  };
}

/**
 * Records a queue write and its Undo step, and returns what is now held; a null token (nothing
 * changed) leaves no step. Answers can arrive out of order, so one to an older write than the
 * last recorded is ignored and returns null. A write with a token raised the version, so at an
 * equal version it is the older one.
 */
export function useRecordUndo() {
  const queryClient = useQueryClient();
  return useCallback(
    (write: UndoableWrite, { undo_token: token, version }: UndoReceipt, summary: string) => {
      const last = lastWrite(queryClient);
      if (token ? version <= last.version : version < last.version) return null;
      const offered = token && !last.spent.includes(token) && version > last.lostAfter;
      return setLastWrite(queryClient, {
        version,
        step: offered ? { token, summary, write } : null,
      });
    },
    [queryClient],
  );
}

/**
 * Button handlers that run `action` once per press. The second click of a double click and the
 * repeats of a held Enter do nothing: the first write can settle between them, so a pending
 * flag alone lets them through as more writes.
 */
export const oncePerPress = (action: (event: MouseEvent) => void) => ({
  onClick: (event: MouseEvent) => {
    if (event.detail <= 1) action(event);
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

/**
 * Keeps a press for the `token` that was shown when it began. Letting go of Space presses a button,
 * so that is refused unless Space went down here, on this token. Enter presses as it goes down.
 * Pointers can overlap, so each has its own token, and `isForShown` tells whether a click is for
 * the token shown now. A click with no press, as assistive technology sends, is. One by a pointer
 * that never went down here is not: this button took the place of the one it pressed.
 */
function usePressedOn(token: string) {
  const space = useRef<string>(undefined);
  const pointers = useRef(new Map<number, string>());
  const lastPointer = useRef<string>(undefined);
  const handlers = {
    onPointerDown: ({ pointerId }: ReactPointerEvent) => {
      pointers.current.set(pointerId, token);
      lastPointer.current = token;
    },
    onKeyDownCapture: ({ key, repeat }: ReactKeyboardEvent) => {
      if (key === " " && !repeat) space.current = token;
    },
    onKeyUp: (event: ReactKeyboardEvent) => {
      if (event.key !== " ") return;
      if (space.current !== token) event.preventDefault();
      space.current = undefined;
    },
  };
  const isForShown = ({ detail, nativeEvent }: MouseEvent) => {
    // Only a pointer's click counts its clicks in `detail`. Most browsers also say which pointer.
    if (detail === 0) return true;
    const { pointerId } = nativeEvent as Partial<PointerEvent>;
    const pressed = pointerId === undefined ? lastPointer.current : pointers.current.get(pointerId);
    return pressed === token;
  };
  return [handlers, isForShown] as const;
}

/** Undo for the change of `token`: it runs only for a press that began on that change. */
function UndoButton({
  token,
  onUndo,
  ...rest
}: { token: string; onUndo: () => void } & ComponentProps<"button">) {
  const [pressHandlers, isForShown] = usePressedOn(token);
  return (
    <button
      type="button"
      className="pp-button"
      aria-keyshortcuts="Control+Z Meta+Z"
      {...rest}
      {...pressHandlers}
      {...oncePerPress((click) => {
        if (isForShown(click)) onUndo();
      })}
    >
      Undo
    </button>
  );
}

/** What takes focus when Undo goes: a queue row, a row's action, or the bar itself. */
const nextControl = (bar: HTMLElement | null) =>
  bar?.parentElement?.querySelector<HTMLElement>('tr[tabindex="0"]') ??
  bar?.parentElement?.querySelector<HTMLElement>('[aria-keyshortcuts="Q"], a[href]') ??
  bar;

/** How often to read the queue again while no read has told whether Undo still holds. */
export const DOUBT_POLL_MS = 5_000;

const UNDO_MUTATION = [...QUEUE_CHANGE, "undo"] as const;

/**
 * The live feedback banner for queue writes: the last change with a visible Undo button, and
 * Ctrl+Z / Cmd+Z anywhere outside text fields and dialogs. Offline the button stays focusable
 * with the reason. One polite message per outcome, "Undone: …" on success.
 */
export function QueueUndoBar() {
  const queryClient = useQueryClient();
  const offline = useConnection() === "offline";
  const reasonId = useId();
  const write = useQuery(undoQuery).data;
  const { step: held, doubtedAt } = write;
  const queue = useQuery({
    ...sendQueueQuery,
    staleTime: 0,
    // Leaving a screen ends the read that `doubtUndo` began, so the next bar reads the queue.
    enabled: ({ state }) => held !== null && doubtedAt !== null && state.dataUpdatedAt < doubtedAt,
    // The core can be out of reach for longer than a read tries. This ends with `enabled`.
    refetchInterval: DOUBT_POLL_MS,
  });
  const step = offeredStep(write, queue);
  const isPast = held !== null && (queue.data?.version ?? 0) > write.version;
  useEffect(() => {
    // For good: that read can be dropped from memory before the step is.
    if (!isPast) return;
    queryClient.setQueryData<LastWrite>(UNDO_KEY, (now) =>
      now?.id === write.id ? { ...now, step: null } : now,
    );
  }, [isPast, queryClient, write.id]);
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
  /** Tells, as the Undo button goes, whether it had the focus. */
  const button = useCallback(
    (undo: HTMLButtonElement) => () => {
      refocus.current = document.activeElement === undo;
    },
    [],
  );
  /** Clears `sent` once spent; false when a later write already replaced or cleared it. */
  const consume = (sent: UndoStep, spent: boolean) => {
    if (lastWrite(queryClient).step?.token !== sent.token) return false;
    if (spent) setLastWrite(queryClient, {});
    return true;
  };
  // Farm and Today each mount a bar, so an Undo sent from one counts for the other.
  const pending = useMutationState({
    filters: { mutationKey: QUEUE_CHANGE, status: "pending" },
    select: sentAtOf,
  }).some((sentAt) => sentAt >= write.version);
  const undo = useMutation({
    mutationKey: UNDO_MUTATION,
    mutationFn: ({ token }: UndoStep & SentAt) =>
      writeCore("undoQueueAction", {}, { undo_token: token }),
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
    if (!step) return;
    // A lost answer drops the step a moment before the page shows that.
    const last = lastWrite(queryClient);
    const read = queryClient.getQueryState<SendQueue>(sendQueueQuery.queryKey);
    if (offeredStep(last, read)?.token !== step.token) return;
    const mayFollow = (change: Mutation) => sentAtOf(change) >= last.version;
    if (queryClient.isMutating({ mutationKey: QUEUE_CHANGE, predicate: mayFollow }) > 0) return;
    if (offline) return setProblem(OFFLINE_REASON);
    undo.mutate({ ...step, sentAt: last.version });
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
          <UndoButton
            ref={button}
            token={step.token}
            onUndo={() => run.current()}
            aria-disabled={offline || pending || undefined}
            aria-describedby={offline ? reasonId : undefined}
          />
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
 * clears a bed or sends anything. The answer's undo token becomes the queue's Undo step, a
 * requeue chip shows the plate until the next queue write or Undo, and one polite message ends
 * with the undo hint. An answer that arrives after a newer write's shows and says nothing.
 */
export function useRequeue() {
  const offline = useConnection() === "offline";
  const record = useRecordUndo();
  const last = useQuery(undoQuery).data;
  /** `write` is the id of the re-queue it shows. */
  const [chip, setChip] = useState<{ write: number; label: string; message: string } | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const known = useQuery({ ...sendQueueQuery, enabled: false }).data?.version !== undefined;
  if ((!offline && problem === OFFLINE_REASON) || (known && problem === NO_VERSION))
    setProblem(null);
  const { change, pending } = useQueueChange({
    name: "re-queue",
    send: ({ item, version }: { item: QueuedSend; version: number; printer: string }) =>
      writeCore("requeueQueuedSend", { id: item.id }, { expected_version: version }),
    onAnswer: (receipt, { item, printer }) => {
      const units = receipt.item.unit_count;
      setProblem(null);
      const recorded = record("re-queue", receipt, `Re-queued ${item.filename} on ${printer}`);
      if (recorded)
        setChip({
          write: recorded.id,
          label: item.filename,
          message: `${item.filename} re-queued on ${printer} · ${units} ${units === 1 ? "unit" : "units"}.${recorded.step ? " Undo with Ctrl+Z." : ""}`,
        });
    },
    onFail: (error, { item }, lost) => {
      const code = error instanceof CoreError ? error.code : undefined;
      const why = (code && REQUEUE_REFUSED[code]) || reason(error);
      setChip(null);
      setProblem(
        lost
          ? noAnswer(`${item.filename} may have been re-queued`, error)
          : `Could not re-queue ${item.filename}: ${why}`,
      );
    },
    rereadRefused: true,
  });
  const blocked = (version: number | undefined) =>
    offline ? OFFLINE_REASON : version === undefined ? NO_VERSION : null;
  const requeue = (item: QueuedSend, printer: string, version: number | undefined) => {
    const why = blocked(version);
    if (why) return setProblem(why);
    if (version !== undefined) change({ item, version, printer }, version);
  };
  const shown = chip?.write === last.id ? chip : null;
  const feedback = (shown || problem) && (
    <div className="pp-queue-requeue">
      {shown && (
        <TravelChip key={shown.write} kind="requeue" label={shown.label} message={shown.message} />
      )}
      {problem && <p role="alert">{problem}</p>}
    </div>
  );
  return { requeue, blocked, pending, feedback };
}
