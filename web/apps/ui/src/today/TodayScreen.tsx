import type {
  CheckoffResultList,
  FarmPrinterList,
  VerifyBatchReceipt,
} from "@print-partner/rust-client";
import { useMutation, useQuery, useQueryClient, type UseQueryResult } from "@tanstack/react-query";
import { useCallback, useEffect, useId, useMemo, useRef, useState, type ReactNode } from "react";
import { Link } from "react-router";
import { checkoffQuery, REFRESH_MS } from "../core/checkoff";
import { CoreError, RedirectedWrite } from "../core/client";
import { useModule } from "../core/modules";
import { readCore, writeCore } from "../core/rust";
import { sendQueueQuery } from "../core/sendQueue";
import { useSpoolJoin } from "../core/spools";
import { tasksQuery, type Task } from "../core/workflow";
import { isAutoRetryableLostSend, lostSend, newKey, resendable } from "../core/writes";
import { useConnection } from "../frame/connection";
import { PointOfUseHelp } from "../frame/PointOfUseHelp";
import { queryScreenState } from "../screen/queryState";
import { QueueUndoBar, requeueable, useRequeue } from "../screen/queueUndo";
import { MutationButton, ScreenTemplate } from "../screen/ScreenTemplate";
import {
  CancelPrintButton,
  useCancelPrint,
  watchingJob,
  type CancelTarget,
} from "../status/CancelPrintDialog";
import {
  bedsBlocking,
  bedsToClear,
  MAX_BURST_BEDS,
  pickedPrinters,
  plural,
  unitKey,
  type Bed,
  type Pick,
  type Unit,
} from "./beds";
import { ClearBeds } from "./ClearBeds";
import { TonightTaskList } from "./TonightTaskList";
import { failedResult, tonightItems, type TonightItem } from "./tonightSort";

type CheckoffResult = CheckoffResultList["results"][number];
type FarmPrinter = FarmPrinterList["printers"][number];


const nothingMarked = (printer: string) =>
  `Nothing was marked on ${printer}: that confirm had already been undone elsewhere. Confirm the bed again.`;

const printersQuery = {
  queryKey: ["core", "printers"],
  queryFn: ({ signal }: { signal: AbortSignal }) => readCore("listPrinters", {}, signal),
  refetchInterval: REFRESH_MS,
} as const;

/** Execution states in which a printer's link cannot report that a print ended. */
const LINK_DOWN = new Set<FarmPrinter["state"]["execution"]>([
  "unreachable",
  "not_set_up",
  "manual",
  "unknown",
]);

/** A burst in flight: the picked units and the idempotency key every resend of it reuses. */
interface Burst {
  picks: Pick[];
  key: string;
  /** Runs only when the core confirms this burst, never when it refuses an undone key. */
  onConfirmed?: () => void;
}

/**
 * One confirm. It sends one burst, or resends every lost burst a reread shows had landed
 * (so each one's receipt and Undo come back) together with the picks they do not cover.
 */
interface Confirm {
  bursts: Burst[];
}

/** Names a burst by the units it confirms, so the same burst finds its unanswered key. */
const burstId = (picks: readonly Pick[]) =>
  picks.map((p) => `${p.bed.result.id}=${p.units.map(unitKey).join(",")}`).join("|");

/** One pending unit of one bed. */
const pendingKey = (bed: Bed, u: Unit) => `${bed.result.id}=${unitKey(u)}`;

interface Undo {
  picks: Pick[];
  receipt: VerifyBatchReceipt;
}

/** The last thing a confirm or undo did, for the live region and the Undo button. */
type Tally =
  | { kind: "confirmed"; undos: Undo[] }
  | { kind: "undone"; printer: string; units: number }
  | { kind: "replayed"; printer: string };

const printersOf = (undos: readonly Undo[]) => pickedPrinters(undos.flatMap((u) => u.picks));

const tallyText = (t: Tally) =>
  t.kind === "confirmed"
    ? `Confirmed ${plural(
        t.undos.reduce((n, u) => n + u.receipt.units_confirmed, 0),
        "unit",
      )} from ${printersOf(t.undos)}.`
    : t.kind === "replayed"
      ? nothingMarked(t.printer)
      : `Undid the ${t.printer} confirmation. ${plural(t.units, "unit")} ${t.units === 1 ? "is" : "are"} waiting again.`;

// The core refuses a key whose burst was undone with 409 `burst_undone:` and writes nothing.
const burstUndone = (error: unknown) =>
  error instanceof CoreError && error.status === 409 && !!error.detail?.startsWith("burst_undone:");
export const retryLostSend = (failures: number, error: Error) =>
  !(error instanceof RedirectedWrite) && failures < 2 && isAutoRetryableLostSend(error);
// A resent undo whose first answer was lost finds the burst already undone.
const ALREADY_UNDONE = "This Checkoff burst was already undone";

function useCheckoff() {
  const client = useQueryClient();
  const [tally, setTally] = useState<Tally | null>(null);
  // Why a Confirm sent nothing: the reread failed, or no picked unit is still waiting.
  const [notice, setNotice] = useState<string | null>(null);
  // The key of each burst that has no answer yet. Confirming the same units again reuses
  // it, so a write that landed while its answer was lost replays its receipt and Undo.
  const unanswered = useRef(new Map<string, { key: string; picks: Pick[] }>());
  // A saved key lasts only while a reread still lists every unit of its burst as pending.
  // Once one is gone, confirming the same units later is a new write with a new key, so a
  // burst that was undone elsewhere is never answered with its old receipt.
  const listed = useRef(new Set<string>());
  const keepWaiting = useCallback((beds: readonly Bed[]) => {
    const waiting = new Set(beds.flatMap((bed) => bed.pending.map((u) => pendingKey(bed, u))));
    listed.current = waiting;
    for (const [id, { picks }] of unanswered.current) {
      const stillPending = picks.every(({ bed, units }) =>
        units.every((u) => waiting.has(pendingKey(bed, u))),
      );
      if (!stillPending) unanswered.current.delete(id);
    }
  }, []);
  const refresh = () =>
    Promise.all([
      client.invalidateQueries({ queryKey: checkoffQuery.queryKey }),
      client.invalidateQueries({ queryKey: tasksQuery.queryKey }),
    ]);
  const undo = useMutation({
    // One token at a time, newest first: the core refuses to undo a burst once a later
    // write touched the same link or Parts. If one fails, the tally keeps only the bursts
    // still confirmed, so it never offers or names a burst that is already undone.
    mutationFn: async (undos: Undo[]) => {
      for (const [i, { receipt }] of [...undos].reverse().entries()) {
        try {
          await writeCore("undoCheckoffBurst", {}, { undo_token: receipt.undo_token });
        } catch (error) {
          if (!(
            error instanceof CoreError &&
            error.status === 409 &&
            error.detail === ALREADY_UNDONE
          )) {
            if (i > 0) setTally({ kind: "confirmed", undos: undos.slice(0, undos.length - i) });
            throw error;
          }
        }
      }
    },
    retry: retryLostSend,
    onError: () => refresh(),
    onSuccess: (_, undos) => {
      setTally({
        kind: "undone",
        printer: printersOf(undos),
        units: undos.reduce((n, u) => n + u.receipt.units_confirmed + u.receipt.units_rejected, 0),
      });
      return refresh();
    },
  });
  const confirm = useMutation({
    // Several landed bursts resent together: a refusal of one keeps the receipts of the
    // others, so their Undo is not lost. A lost answer fails the whole resend, which is
    // safe to repeat because every burst keeps its key.
    mutationFn: async ({ bursts }: Confirm) => {
      const receipts: (VerifyBatchReceipt | Error)[] = [];
      for (const { picks, key } of bursts) {
        const sent = writeCore(
          "verifyCheckoffBurst",
          {},
          {
            idempotency_key: key,
            beds: picks.map(({ bed, units }) => ({
              link_id: bed.result.id,
              decisions: units.map((u) => ({
                part_id: u.part_id,
                unit_index: u.unit_index,
                result: "confirmed" as const,
              })),
            })),
          },
        );
        receipts.push(
          await sent.catch((error: Error) => {
            if (lostSend(error)) throw error;
            if (bursts.length === 1 && !burstUndone(error)) throw error;
            return error;
          }),
        );
      }
      return receipts;
    },
    retry: retryLostSend,
    onMutate: () => {
      setNotice(null);
      undo.reset();
    },
    onError: (error, { bursts }) => {
      if (lostSend(error)) return;
      for (const { picks } of bursts) unanswered.current.delete(burstId(picks));
      return refresh();
    },
    onSuccess: async (receipts, { bursts }) => {
      for (const { picks } of bursts) unanswered.current.delete(burstId(picks));
      undo.reset();
      await refresh();
      const answered = bursts.flatMap((burst, i) => {
        const receipt = receipts[i]!;
        return receipt instanceof Error ? [] : [{ burst, receipt }];
      });
      const refusals = bursts.flatMap(({ picks }, i) => {
        const receipt = receipts[i]!;
        return receipt instanceof Error && !burstUndone(receipt)
          ? [`Not marked on ${pickedPrinters(picks)}: ${receipt.message}`]
          : [];
      });
      const undone = bursts.filter((_, i) => burstUndone(receipts[i]));
      const undoneOn = pickedPrinters(undone.flatMap(({ picks }) => picks));
      if (answered.length > 0 && undone.length > 0) refusals.push(nothingMarked(undoneOn));
      if (refusals.length > 0) setNotice(refusals.join(" "));
      if (answered.length > 0) {
        setTally({
          kind: "confirmed",
          undos: answered.map(({ burst, receipt }) => ({ picks: burst.picks, receipt })),
        });
        for (const { burst } of answered) burst.onConfirmed?.();
        return;
      }
      if (undone.length > 0) setTally({ kind: "replayed", printer: undoneOn });
    },
  });
  // Set while a confirm rereads before it decides what to send, so a second click waits.
  const deciding = useRef(false);
  /**
   * Sends the picks as one burst, and calls `onConfirmed` once the core confirms it. The
   * same picks as a burst that got no answer reuse its key. Picks that only overlap such a
   * burst reread the results first: if one of those bursts landed, it is resent with its key
   * so the core replays its receipt and Undo; if none did, the picks the reread still lists as
   * pending go as a new burst. If the reread fails, nothing is sent and those bursts keep their
   * keys, so their receipts and Undo stay reachable.
   */
  const confirmPicks = async (picks: Pick[], onConfirmed?: () => void) => {
    // One write at a time: a confirm never resets a pending Undo, and the reverse.
    if (confirm.isPending || undo.isPending || deciding.current) return;
    if (picks.length === 0 || picks.length > MAX_BURST_BEDS) return;
    const id = burstId(picks);
    const saved = unanswered.current.get(id);
    if (saved) {
      confirm.mutate({ bursts: [{ picks, key: saved.key, onConfirmed }] });
      return;
    }
    const beds = new Set(picks.map((p) => p.bed.result.id));
    const overlaps = [...unanswered.current.entries()].filter(([, u]) =>
      u.picks.some((p) => beds.has(p.bed.result.id)),
    );
    let sending = picks;
    if (overlaps.length > 0) {
      deciding.current = true;
      setNotice(null);
      try {
        const fresh = await client.fetchQuery({ ...checkoffQuery, staleTime: 0 });
        keepWaiting(bedsToClear(fresh.results, String));
      } catch {
        setNotice(
          `Nothing was sent: could not reread the results to check the earlier confirm on ${pickedPrinters(overlaps.flatMap(([, lost]) => lost.picks))}. Confirm again once the core answers.`,
        );
        return;
      } finally {
        deciding.current = false;
      }
      // A burst is all or nothing, so it landed only if no unit of it is waiting any more.
      // One that lost only some units had them confirmed by another write; it never landed.
      const landed = overlaps.filter(([, lost]) =>
        lost.picks.every(({ bed, units }) =>
          units.every((u) => !listed.current.has(pendingKey(bed, u))),
        ),
      );
      if (landed.length > 0) {
        const replaying = new Set(
          landed.flatMap(([, lost]) =>
            lost.picks.flatMap(({ bed, units }) => units.map((u) => pendingKey(bed, u))),
          ),
        );
        const rest = picks
          .map(({ bed, units }) => ({
            bed,
            units: units.filter(
              (u) => listed.current.has(pendingKey(bed, u)) && !replaying.has(pendingKey(bed, u)),
            ),
          }))
          .filter(({ units }) => units.length > 0);
        const extra = rest.length > 0 ? [{ picks: rest, key: newKey(), onConfirmed }] : [];
        for (const burst of extra) unanswered.current.set(burstId(burst.picks), burst);
        confirm.mutate({ bursts: [...landed.map(([, burst]) => burst), ...extra] });
        return;
      }
      sending = picks
        .map(({ bed, units }) => ({
          bed,
          units: units.filter((u) => listed.current.has(pendingKey(bed, u))),
        }))
        .filter(({ units }) => units.length > 0);
      if (sending.length === 0) {
        setNotice("Nothing was sent: the picked units are no longer waiting.");
        return;
      }
      // A lost burst that never landed and whose units all go again is replaced by this one.
      const resent = new Set(
        sending.flatMap(({ bed, units }) => units.map((u) => pendingKey(bed, u))),
      );
      for (const [lostId, lost] of overlaps) {
        const covered = lost.picks.every(({ bed, units }) =>
          units.every((u) => resent.has(pendingKey(bed, u))),
        );
        if (covered) unanswered.current.delete(lostId);
      }
    }
    const key = newKey();
    unanswered.current.set(burstId(sending), { key, picks: sending });
    confirm.mutate({ bursts: [{ picks: sending, key, onConfirmed }] });
  };
  // Retry of a confirm that got no answer. It rereads the results first. A burst is all or
  // nothing, so only when no sent unit is listed any more did the write land, and the same
  // request and key go again for the core to replay the receipt. Otherwise the units still
  // listed go through `confirmPicks`: all of them reuse the saved key, and a remainder (some
  // were confirmed by another write) is a new burst.
  const retryConfirm = async () => {
    const sent = confirm.variables!;
    try {
      const fresh = await client.fetchQuery({ ...checkoffQuery, staleTime: 0 });
      keepWaiting(bedsToClear(fresh.results, String));
    } catch {
      // An unreadable reread keeps the last one.
    }
    const waiting = (bed: Bed, u: Unit) => listed.current.has(pendingKey(bed, u));
    const landed = sent.bursts.every(({ picks }) =>
      picks.every(({ bed, units }) => !units.some((u) => waiting(bed, u))),
    );
    const [only] = sent.bursts;
    if (landed) {
      confirm.mutate(sent);
      return;
    }
    if (sent.bursts.length > 1) {
      // Each burst follows the same rule: one with no unit or every unit still waiting goes
      // again with its key, and one partly confirmed by another write sends what is left.
      const bursts = sent.bursts.map((burst) => {
        const left = burst.picks
          .map(({ bed, units }) => ({ bed, units: units.filter((u) => waiting(bed, u)) }))
          .filter(({ units }) => units.length > 0);
        const count = (picks: Pick[]) => picks.reduce((n, p) => n + p.units.length, 0);
        if (left.length === 0 || count(left) === count(burst.picks)) return burst;
        const rest = { ...burst, picks: left, key: newKey() };
        unanswered.current.set(burstId(left), rest);
        return rest;
      });
      confirm.mutate({ bursts });
      return;
    }
    const still = only!.picks
      .map(({ bed, units }) => ({ bed, units: units.filter((u) => waiting(bed, u)) }))
      .filter(({ units }) => units.length > 0);
    await confirmPicks(still, only!.onConfirmed);
  };
  // Only the newest write's failure shows, so an old confirm error never hides a failed Undo.
  const undoBurst = (tallied: Undo[]) => {
    if (undo.isPending || confirm.isPending || deciding.current) return;
    confirm.reset();
    undo.mutate(tallied);
  };
  return { confirm, confirmPicks, keepWaiting, retryConfirm, undo, undoBurst, tally, notice };
}

type Checkoff = ReturnType<typeof useCheckoff>;

/**
 * The live tally, Undo, and a Retry (`retryConfirm` for a confirm, the same request and
 * key for an Undo).
 */
function CheckoffStatus({ checkoff }: { checkoff: Checkoff }) {
  const { confirm, retryConfirm, undo, undoBurst, tally, notice } = checkoff;
  const failure = confirm.isError
    ? {
        what: "Could not confirm what came off.",
        error: confirm.error,
        resend: retryConfirm,
      }
    : undo.isError
      ? {
          what: "Could not undo the confirmation.",
          error: undo.error,
          resend: () => undo.mutate(undo.variables),
        }
      : null;
  return (
    <>
      <div role="status" aria-label="Checkoff tally" className="pp-tally">
        {tally && (
          <p>
            {tallyText(tally)}{" "}
            {tally.kind === "confirmed" && (
              <MutationButton onClick={() => undoBurst(tally.undos)}>Undo</MutationButton>
            )}
          </p>
        )}
      </div>
      {notice && (
        <div role="alert" className="pp-banner" data-kind="error">
          <p>{notice}</p>
        </div>
      )}
      {failure && (
        <div role="alert" className="pp-banner" data-kind="error">
          <p>{failure.what}</p>
          <p className="pp-banner-detail">{failure.error.message}</p>
          {resendable(failure.error) && (
            <MutationButton onClick={failure.resend}>Retry</MutationButton>
          )}
        </div>
      )}
    </>
  );
}

const taskUnitCount = (action: Task["next_action"]) =>
  action.unit_count === null ? null : plural(action.unit_count, "unit");

/** The hero when no bed waits: the top-ranked task, its reason and what it covers. */
function TopTask({ task }: { task: Task }) {
  const { item_count, issue_count } = task.next_action;
  const counts = [
    taskUnitCount(task.next_action),
    item_count === null ? null : plural(item_count, "item"),
    issue_count === null ? null : plural(issue_count, "issue"),
  ].filter((count) => count !== null);
  return (
    <section className="pp-hero" aria-labelledby="pp-hero-title">
      <h2 id="pp-hero-title">{task.next_action.label}</h2>
      <p className="pp-hero-reason">
        <Link to={`/builds/${task.plan_id}`} className="pp-link">
          {task.build_name}
        </Link>
        {`: ${task.next_action.reason}`}
      </p>
      {counts.length > 0 && <p className="pp-diff">{counts.join(", ")}</p>}
    </section>
  );
}

/** Prints a down printer was watching: kept on Today so no job drops out of sight. */
function UnseenPrints({
  results,
  printerName,
  linkNote,
}: {
  results: CheckoffResult[];
  printerName: (id: string) => string;
  linkNote: (printerId: string) => string | null;
}) {
  if (results.length === 0) return null;
  return (
    <section aria-labelledby="pp-unseen-title">
      <h2 id="pp-unseen-title">Prints the app cannot see finish</h2>
      <ul className="pp-unseen">
        {results.map((r) => (
          <li key={r.id}>
            {`${printerName(r.printer_id)}: ${r.filename}. ${linkNote(r.printer_id)}, so check it off by hand in the `}
            <Link to={`/builds/${r.profile_id}/checkoff`} className="pp-link">
              Build&apos;s Checkoff tab
            </Link>
            .
          </li>
        ))}
      </ul>
    </section>
  );
}

/** The ranked list. A failed reread keeps the last list beside the error and its Retry. */
function RankedTasks({
  query,
  skipTop,
}: {
  query: UseQueryResult<{ tasks: Task[] }>;
  skipTop: boolean;
}) {
  const notice = query.isError && (
    <div role="alert" className="pp-banner" data-kind="error">
      <p>
        {query.data
          ? "Could not refresh ranked tasks. Showing the last list."
          : "Could not load ranked tasks."}
      </p>
      <p className="pp-banner-detail">{query.error.message}</p>
      <button type="button" className="pp-button" onClick={() => void query.refetch()}>
        Retry
      </button>
    </div>
  );
  if (!query.data) return notice || <p className="pp-muted">Loading ranked tasks.</p>;
  const tasks = skipTop ? query.data.tasks.slice(1) : query.data.tasks;
  return (
    <>
      {notice}
      {tasks.length === 0 ? (
        <div>
          <p className="pp-muted">No other open tasks.</p>
          <Link to="/builds" className="pp-link">View Builds</Link>
        </div>
      ) : (
        <ol className="pp-tasks" aria-label="Ranked tasks">
          {tasks.map((task) => {
            const action = task.next_action;
            const units = action.stage_id === "checkoff" ? taskUnitCount(action) : null;
            return (
              <li key={task.plan_id}>
                <Link to={`/builds/${task.plan_id}`} className="pp-link">
                  {task.build_name}
                </Link>{" "}
                {action.label}
                {units && ` (${units})`}
                {task.attention && <span className="pp-tag">Needs you</span>}
                <span className="pp-fact-detail">{task.rank_reason}</span>
              </li>
            );
          })}
        </ol>
      )}
    </>
  );
}

/**
 * Tonight's printers by severity. Hidden while the Farm module is off and when the farm has
 * no printers, so a fresh install shows only its setup prompt.
 */
const CANCELABLE = new Set<TonightItem["severity"]>(["printing", "spool_light", "paused"]);

function Tonight({
  printers,
  results,
  onCancel,
}: {
  printers: UseQueryResult<FarmPrinterList>;
  results: readonly CheckoffResult[];
  onCancel: (target: CancelTarget & { job: NonNullable<CancelTarget["job"]> }) => void;
}) {
  const list = printers.data?.printers;
  const items = useMemo(() => tonightItems(list ?? [], results), [list, results]);
  const failing = items.some((item) => item.severity === "failed");
  const queue = useQuery({ ...sendQueueQuery, enabled: failing });
  const requeue = useRequeue();
  const reasonId = useId();
  if (list?.length === 0) return null;
  const byId = new Map((list ?? []).map((p) => [p.id, p]));
  // A failed printer's plate can be re-queued only when the queue still lists the send that
  // printed it; otherwise its step stays the Checkoff link.
  const sendOf = (item: TonightItem) => {
    const p = byId.get(item.id);
    const failed = p && item.status === "Failed" ? failedResult(results, p) : undefined;
    if (!p || !failed) return undefined;
    return (queue.data?.items ?? [])
      .filter(
        (q) =>
          q.printer_id === p.id &&
          q.profile_id === failed.profile_id &&
          q.filename === failed.filename &&
          requeueable(q),
      )
      .sort((a, b) => (b.updated_at ?? "").localeCompare(a.updated_at ?? ""))[0];
  };
  const requeueRow = (item: TonightItem) => {
    const send = sendOf(item);
    if (send) requeue.requeue(send, item.printer, queue.data?.version);
  };
  const blocked = requeue.blocked(queue.data?.version);
  const showReason = blocked !== null && items.some((item) => sendOf(item));
  const action = (item: TonightItem) =>
    sendOf(item) && (
      <button
        type="button"
        className="pp-button pp-tonight-action"
        aria-label={`Re-queue ${item.printer}`}
        aria-keyshortcuts="Q"
        aria-disabled={blocked || requeue.pending ? true : undefined}
        aria-describedby={blocked ? reasonId : undefined}
        onClick={() => requeueRow(item)}
      >
        Re-queue
      </button>
    );
  // Cancel print on a running printer (spool too light is one) or a paused one; the trigger
  // says why when it cannot.
  const controls = (item: TonightItem) => {
    const p = byId.get(item.id);
    if (!p || !CANCELABLE.has(item.severity)) return null;
    return (
      <CancelPrintButton
        target={{
          printerId: p.id,
          printerName: p.name,
          kind: p.integration?.kind ?? null,
          execution: p.state.execution,
          progress: p.progress_percent,
          job: watchingJob(results, p.id),
        }}
        onOpen={onCancel}
      />
    );
  };
  return (
    <section aria-labelledby="pp-tonight-title">
      <h2 id="pp-tonight-title">Tonight</h2>
      {list ? (
        <>
          <QueueUndoBar />
          {requeue.feedback}
          {showReason && (
            <p id={reasonId} className="pp-mutation-reason">
              Re-queue is off: {blocked}
            </p>
          )}
          <TonightTaskList
            items={items}
            controls={controls}
            action={action}
            onRowKey={(item, event) => {
              if (event.key.toLowerCase() !== "q" || event.ctrlKey || event.metaKey) return;
              if (event.altKey || !sendOf(item)) return;
              event.preventDefault();
              if (!event.repeat) requeueRow(item);
            }}
          />
        </>
      ) : printers.isError ? (
        <p className="pp-muted">Printer states could not be read.</p>
      ) : (
        <p className="pp-muted">Loading printer states.</p>
      )}
    </section>
  );
}

/**
 * Today: the hero task, Tonight's printers by severity, and the ranked list. Beds waiting
 * for a person come first, and each confirms with one verify-batch request and an Undo.
 * With printer links down the same confirm is the manual checkoff, and prints a down
 * printer was watching stay listed.
 */
export function TodayScreen({ firstRunPrompt = null }: { firstRunPrompt?: ReactNode } = {}) {
  const connection = useConnection();
  const farm = useModule("farm");
  const results = useQuery(checkoffQuery);
  const tasks = useQuery({ ...tasksQuery, refetchInterval: REFRESH_MS });
  const farmOn = farm?.state === "on";
  const printers = useQuery({ ...printersQuery, enabled: farmOn, select: useSpoolJoin(farmOn) });
  const checkoff = useCheckoff();
  const cancel = useCancelPrint();
  const byId = new Map((printers.data?.printers ?? []).map((p) => [p.id, p]));
  const printerName = (id: string) => byId.get(id)?.name ?? id;
  const { keepWaiting } = checkoff;
  useEffect(() => {
    if (results.data) keepWaiting(bedsToClear(results.data.results, String));
  }, [results.data, keepWaiting]);
  // Why a printer's link cannot report a finished print, or null when it can. A failed,
  // pending or switched-off farm read says nothing about links, so it never counts as up
  // or as down.
  const linkNote = (id: string) => {
    if (farm && farm.state !== "on") return "The Farm module is off";
    if (printers.isError) return "Printer links could not be read";
    if (!printers.data) return "Printer links not read yet";
    const printer = byId.get(id);
    return !printer || LINK_DOWN.has(printer.state.execution) ? "Printer link down" : null;
  };
  return (
    <>
      <ScreenTemplate
        title="Today"
        subnav={
          <div className="pp-screen-actions">
            <PointOfUseHelp topic="today" />
          </div>
        }
        state={queryScreenState(results, connection)}
        renderData={(data) => {
          const beds = bedsToClear(data.results, printerName);
          const unseen = data.results.filter(
            (r) => r.state === "watching" && linkNote(r.printer_id) !== null,
          );
          const top = tasks.data?.tasks[0];
          const showFirstRunPrompt =
            results.isSuccess &&
            beds.length === 0 &&
            tasks.data !== undefined &&
            tasks.data.tasks.length === 0;
          return (
            <>
              {tasks.data?.disk_notice ? (
                <p role="status" className="pp-banner">
                  {tasks.data.disk_notice}
                </p>
              ) : null}
              <CheckoffStatus checkoff={checkoff} />
              {showFirstRunPrompt && firstRunPrompt}
              {beds.length > 0 ? (
                <ClearBeds
                  beds={beds}
                  blocking={bedsBlocking(data.results, printerName, beds)}
                  linkNote={linkNote}
                  confirm={checkoff.confirmPicks}
                />
              ) : (
                top && <TopTask task={top} />
              )}
              <UnseenPrints results={unseen} printerName={printerName} linkNote={linkNote} />
              {farm?.state === "on" && (
                <Tonight printers={printers} results={data.results} onCancel={cancel.open} />
              )}
              <h2>Ranked tasks</h2>
              <RankedTasks query={tasks} skipTop={beds.length === 0} />
            </>
          );
        }}
        empty={{ message: "Nothing waits for you." }}
      />
      {cancel.dialog}
    </>
  );
}
