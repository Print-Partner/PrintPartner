import type { ReflowResult, ScheduleView } from "@print-partner/rust-client";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  use,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
} from "react";
import { CoreError } from "../core/client";
import { writeCore } from "../core/rust";
import { scheduleQuery } from "../core/schedule";
import { reason, resendable } from "../core/writes";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import { Dialog } from "../frame/Dialog";
import { endPress } from "../frame/press";
import { SingleKeys, useScreenKey } from "../frame/useShortcuts";
import { durationText, KIND_WORDS, plural } from "./plate";
import {
  lastWriteId,
  oncePerPress,
  rereadQueue,
  useAnnouncer,
  useLastWriteId,
  useRecordUndo,
  warnOfWrite,
  type UndoReceipt,
} from "./queueUndo";
import "./reflow.css";

type Preview = Extract<ReflowResult, { mode: "preview" }>;
type Move = Preview["moves"][number];
type Skip = Preview["skipped"][number];
type Block = ScheduleView["printers"][number]["blocks"][number];
type Printers = readonly { id: string; name: string }[];

const SKIP_WORDS: Record<Skip["reason_code"], string> = {
  profile_mismatch: "Profile mismatch",
  nozzle_mismatch: "Nozzle mismatch",
  printer_offline: "Printer offline",
  printer_busy: "Printer busy",
  wrong_filament: "Wrong filament",
  spool_too_light: "Spool too light",
};

const APPLY_REFUSED: Record<string, string> = {
  queue_changed:
    "The queue, a printer or a spool changed since this preview, so nothing moved. Preview again to see the new plan.",
  not_found:
    "This preview was already applied or is no longer kept, so this press moved nothing. Preview again to see the queue as it is now.",
};

async function readPreview(): Promise<Preview> {
  const answer = await writeCore("reflowSendQueue", {}, { mode: "preview" });
  if (answer.mode !== "preview") throw new Error("The core did not answer with a preview.");
  return answer;
}

async function applyPreview(previewId: string) {
  const answer = await writeCore("reflowSendQueue", {}, { mode: "apply", preview_id: previewId });
  if (answer.mode !== "apply") throw new Error("The core did not answer that it applied Reflow.");
  return answer;
}

const applyProblem = (error: Error) =>
  (error instanceof CoreError && APPLY_REFUSED[error.code ?? ""]) ||
  (resendable(error)
    ? `The core's answer did not arrive, so the plates may have moved. Check the queue before you try again. ${reason(error)}`
    : `Nothing moved: ${reason(error)}`);

/** "364 g recorded, 1 plate has no weight": a missing value is counted, never taken as zero. */
function total(values: (number | null)[], words: (sum: number) => string, missing: string) {
  const known = values.filter((value) => value !== null);
  const unknown = values.length - known.length;
  if (known.length === 0) return `${missing} not recorded`;
  const sum = words(known.reduce((a, b) => a + b, 0));
  return unknown === 0 ? sum : `${sum} (${plural(unknown, "plate")} with no ${missing})`;
}

function movesSummary(moves: readonly Move[], blocks: ReadonlyMap<string, Block> | null) {
  const targets = new Set(moves.map((move) => move.to_printer_id)).size;
  const head = `Moves ${plural(moves.length, "plate")} to ${plural(targets, "printer")}`;
  if (!blocks) return `${head}.`;
  const facts = moves.map((move) => blocks.get(move.item_id));
  const grams = total(
    facts.map((block) => block?.grams ?? null),
    (sum) => `${sum} g`,
    "weight",
  );
  const time = total(
    facts.map((block) => block?.estimated_duration_seconds || null),
    durationText,
    "print time",
  );
  return `${head}: ${grams}, ${time}.`;
}

function buildName(plate: Move | Skip, block: Block | undefined) {
  if (plate.build_id === null) return "No Build";
  return block?.build_name?.trim() || `Build #${plate.build_id}`;
}

type Bar = { id: string; label: string; seconds: number | null; isNew: boolean };

function targetBars(
  moves: readonly Move[],
  view: ScheduleView,
  blocks: ReadonlyMap<string, Block>,
) {
  const targets = [...new Set(moves.map((move) => move.to_printer_id))];
  return targets.map((id) => {
    const moved = moves.filter((move) => move.to_printer_id === id);
    // The schedule is a later read than the preview, so it can hold a moved plate here already.
    const held = (view.printers.find((printer) => printer.printer_id === id)?.blocks ?? []).filter(
      (block) => !moves.some((move) => move.item_id === block.id),
    );
    const bars: Bar[] = [
      ...held.map((block) => ({
        id: block.id,
        label: [KIND_WORDS[block.kind], block.filename].filter(Boolean).join(" · "),
        seconds: block.estimated_duration_seconds || null,
        isNew: false,
      })),
      ...moved.map((move) => ({
        id: move.item_id,
        label: `New · ${move.filename}`,
        seconds: blocks.get(move.item_id)?.estimated_duration_seconds || null,
        isNew: true,
      })),
    ];
    return { id, bars, seconds: bars.reduce((sum, bar) => sum + (bar.seconds ?? 0), 0) };
  });
}

/** Each target printer's plates in queue order, on one time scale, with the new ones marked. */
function TargetStrip({
  targets,
  nameOf,
}: {
  targets: ReturnType<typeof targetBars>;
  nameOf: (id: string) => string;
}) {
  const heading = useId();
  const longest = Math.max(1, ...targets.map((target) => target.seconds));
  return (
    <section aria-labelledby={heading}>
      <h3 id={heading}>Target printers after Reflow</h3>
      <p className="pp-muted">
        Plates are in queue order. A longer bar is a longer print. A long queue continues on the
        next line, and its shortest bars are only as wide as their text needs. A dashed bar is new.
      </p>
      <dl className="pp-reflow-strip">
        {targets.map(({ id, bars }) => (
          <div key={id}>
            <dt>{nameOf(id)}</dt>
            <dd>
              <ol>
                {bars.map((bar) => (
                  <li
                    key={bar.id}
                    data-new={bar.isNew || undefined}
                    style={
                      bar.seconds === null
                        ? undefined
                        : // Under 100%, so rounding never wraps the longest printer's last bar.
                          ({ "--pp-bar": `${(bar.seconds / longest) * 99.9}%` } as CSSProperties)
                    }
                  >
                    <span>{bar.label}</span>
                    <span className="num">
                      {bar.seconds === null ? "Time not recorded" : durationText(bar.seconds)}
                    </span>
                  </li>
                ))}
              </ol>
            </dd>
          </div>
        ))}
      </dl>
    </section>
  );
}

function Plan({ preview, printers }: { preview: Preview; printers: Printers }) {
  const schedule = useQuery({ ...scheduleQuery, refetchOnMount: "always" });
  // Only a schedule read for this preview: an older one can show plates where they no longer are.
  const view = schedule.isFetchedAfterMount && !schedule.isError ? schedule.data : undefined;
  // A new plan, then its print times, move the buttons: the next press may be aimed at what was
  // there, so it must not apply a plan nobody has read.
  const timed = view !== undefined;
  useLayoutEffect(endPress, [timed, schedule.isError]);
  const { moves, skipped } = preview;
  const names = new Map(printers.map(({ id, name }) => [id, name]));
  const nameOf = (id: string) => names.get(id) ?? id;
  const blocks =
    view && new Map(view.printers.flatMap((p) => p.blocks.map((block) => [block.id, block])));
  const details = (plate: Move | Skip) => {
    const block = blocks?.get(plate.item_id);
    return [
      buildName(plate, block),
      block?.estimated_duration_seconds ? durationText(block.estimated_duration_seconds) : null,
      block && block.grams !== null ? `${block.grams} g` : null,
    ]
      .filter(Boolean)
      .join(", ");
  };
  return (
    <>
      <p>
        <strong>
          {moves.length > 0
            ? movesSummary(moves, blocks ?? null)
            : skipped.length > 0
              ? "No plate can move now."
              : "Nothing to move: no queued plate is waiting on a busy or offline printer."}
        </strong>{" "}
        {moves.length > 0 && "Nothing moves until you apply, and one Undo puts every plate back. "}
        Reflow never sends a file to a printer.
      </p>
      {moves.length > 0 && (
        <section aria-label="Plates that move">
          <h3>Moves</h3>
          <ul className="pp-reflow-plates">
            {moves.map((move) => (
              <li key={move.item_id}>
                <span>
                  <strong>{move.filename}</strong> ({details(move)}) from{" "}
                  {nameOf(move.from_printer_id)} to <strong>{nameOf(move.to_printer_id)}</strong>
                </span>
                <span className="pp-reflow-why">{move.reason}</span>
              </li>
            ))}
          </ul>
        </section>
      )}
      {skipped.length > 0 && (
        <section aria-label="Plates that stay">
          <h3>Stays: {plural(skipped.length, "plate")}</h3>
          <ul className="pp-reflow-plates">
            {skipped.map((skip) => (
              <li key={skip.item_id}>
                <span>
                  <strong>{skip.filename}</strong> ({details(skip)}): {SKIP_WORDS[skip.reason_code]}
                </span>
                <span className="pp-reflow-why">{skip.reason}</span>
              </li>
            ))}
          </ul>
        </section>
      )}
      {moves.length > 0 && !view && !schedule.isError && <p role="status">Reading print times…</p>}
      {moves.length > 0 && schedule.isError && (
        <p className="pp-muted">Could not read print times: {reason(schedule.error)}</p>
      )}
      {moves.length > 0 && view && blocks && (
        <TargetStrip targets={targetBars(moves, view, blocks)} nameOf={nameOf} />
      )}
    </>
  );
}

/** Why Apply is off: what the last request came to, with a new preview, or the plan's own reason. */
function WhyNoApply({
  id,
  problem,
  off,
  onAgain,
}: {
  id: string;
  problem: string | null;
  off: string | null;
  onAgain: () => void;
}) {
  if (!problem)
    return (
      off && (
        <p id={id} className="pp-mutation-reason">
          {off}
        </p>
      )
    );
  return (
    <>
      <p id={id} role="alert">
        {problem}
      </p>
      <p>
        <button type="button" className="pp-button" {...oncePerPress(onAgain)}>
          Preview again
        </button>
      </p>
    </>
  );
}

function ReflowDialog({
  printers,
  onClose,
  onApplied,
}: {
  printers: Printers;
  onClose: () => void;
  onApplied: (summary: string, receipt: UndoReceipt) => void;
}) {
  const queryClient = useQueryClient();
  const offline = useConnection() === "offline";
  const why = useId();
  const keep = useRef<HTMLButtonElement>(null);
  // Reflow opens on the choice that changes nothing, before the preview has loaded.
  useEffect(() => keep.current?.focus(), []);
  // "always": offline, a request fails at once. A paused one would hold the dialog open and then
  // send itself on reconnect.
  const preview = useMutation({ mutationFn: readPreview, networkMode: "always" });
  const { mutate: ask } = preview;
  const asked = useRef(false);
  useEffect(() => {
    if (asked.current) return;
    asked.current = true;
    ask();
  }, [ask]);
  const shown = useRef(false);
  useEffect(() => {
    shown.current = true;
    return () => {
      shown.current = false;
    };
  }, []);
  // The outcome shows at once; it never waits for the queue to be read again.
  const apply = useMutation({
    mutationFn: applyPreview,
    networkMode: "always",
    onMutate: () => lastWriteId(queryClient),
    onSuccess: (receipt) => {
      onApplied(`Reflow moved ${plural(receipt.moves.length, "plate")}`, receipt);
      void rereadQueue(queryClient);
    },
    onError: (error, _previewId, since) => {
      // `G` then a key, or Back, leaves the screen and its dialog while the core still answers.
      if (!shown.current && since !== undefined) {
        warnOfWrite(queryClient, since, `Reflow: ${applyProblem(error)}`);
      }
      void rereadQueue(queryClient);
    },
  });
  const again = () => {
    endPress();
    apply.reset();
    keep.current?.focus();
    ask();
  };
  const close = () => !apply.isPending && onClose();
  const plan = preview.data;
  const nothing = plan?.moves.length === 0 ? "There is nothing to apply." : null;
  const off = plan && offline ? OFFLINE_REASON : nothing;
  const problem = preview.isError
    ? `Could not preview Reflow: ${reason(preview.error)}`
    : apply.isError
      ? applyProblem(apply.error)
      : null;
  const ready = plan && plan.moves.length > 0 && !offline && !apply.isPending && !problem;
  return (
    <Dialog title="Reflow the queue" onClose={close} className="pp-reflow">
      {plan ? (
        <Plan preview={plan} printers={printers} />
      ) : (
        !problem && (
          <p id={why} role="status">
            Checking which queued plates can move…
          </p>
        )
      )}
      {/* Beside the choices, which stay in view: a long plan would hide the outcome above it. */}
      <div className="pp-reflow-foot">
        <WhyNoApply id={why} problem={problem} off={off} onAgain={again} />
        <div className="pp-dialog-actions">
          <button
            ref={keep}
            type="button"
            className="pp-button"
            aria-disabled={apply.isPending || undefined}
            {...oncePerPress(close)}
          >
            Keep the plan
          </button>
          <button
            type="button"
            className="pp-button pp-button-primary"
            aria-disabled={!ready || undefined}
            aria-describedby={problem || off || !plan ? why : undefined}
            {...oncePerPress(() => ready && apply.mutate(plan.preview_id))}
          >
            {apply.isPending ? "Applying…" : "Apply reflow"}
          </button>
        </div>
      </div>
    </Dialog>
  );
}

/**
 * Reflow for the send queue: a button, and `F` while it is mounted. Both open a preview of
 * which queued plates would leave a busy or offline printer. Apply moves them all or none and
 * becomes the queue's one Undo step. Mount it beside `QueueUndoBar`, which shows that step.
 */
export function ReflowControl({ printers }: { printers: Printers }) {
  const offline = useConnection() === "offline";
  const reasonId = useId();
  const [open, setOpen] = useState(false);
  const [said, say] = useAnnouncer();
  // The write the message is about: it offers an Undo that ends with the next write.
  const [saidOf, setSaidOf] = useState<number>();
  const lastId = useLastWriteId();
  const recordUndo = useRecordUndo();
  const start = () => {
    if (!offline) return setOpen(true);
    setSaidOf(undefined);
    say(OFFLINE_REASON);
  };
  useScreenKey("f", start);
  const singleKeys = use(SingleKeys);
  return (
    <div className="pp-reflow-control">
      <button
        type="button"
        className="pp-button"
        aria-haspopup="dialog"
        aria-keyshortcuts={singleKeys ? "F" : undefined}
        aria-disabled={offline || undefined}
        aria-describedby={offline ? reasonId : undefined}
        onClick={start}
      >
        Reflow the queue…
      </button>
      {offline && (
        <span id={reasonId} className="pp-mutation-reason">
          {OFFLINE_REASON}
        </span>
      )}
      <p role="status" aria-live="polite" className="pp-visually-hidden">
        {(saidOf === undefined || saidOf === lastId) && said}
      </p>
      {open && (
        <ReflowDialog
          printers={printers}
          onClose={() => setOpen(false)}
          onApplied={(summary, receipt) => {
            const recorded = recordUndo("reflow", receipt, summary);
            setSaidOf(recorded?.id);
            say(`${summary}.${recorded?.step ? " Undo with Ctrl+Z." : ""}`);
            setOpen(false);
          }}
        />
      )}
    </div>
  );
}
