import type { DraftWorkspace } from "@print-partner/rust-client";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { CoreError, RedirectedWrite } from "../core/client";
import { PLAN_NETWORK, planScope } from "../core/planNetwork";
import { writeCore } from "../core/rust";
import { useHere, whileHere } from "../core/whileHere";
import { isAutoRetryableResend, newKey, resendable } from "../core/writes";
import { useConnection } from "../frame/connection";
import { useKeptPage } from "../frame/SignedOutBanner";
import { plural } from "../today/beds";
import {
  conflictOptions,
  conflictQuestion,
  refusalText,
  unitConflicts,
  type PlanData,
  type UnitConflict,
  type UnitDecision,
} from "./plan";

export const planKey = (id: number) => ["core", "plan", id] as const;

export const shouldRetryReconcile = (failures: number, error: Error) =>
  !(error instanceof RedirectedWrite) && failures < 2 && isAutoRetryableResend(error);

interface ReconcileSend {
  decisions: UnitDecision[];
  key: string;
}

/**
 * Saves and selects the draft's Required-unit reconciliation: the core's automatic one
 * (no decisions), or the user's decisions. It shares the draft writes' scope, so it runs
 * after any save still queued, and its body names the snapshot the last write left. A
 * lost send is resent with the same key and body; so is the next send of the same
 * decisions after an unconfirmed outcome, and the core replays the first answer. A match that
 * still waits when the gate closes is not sent.
 */
function useReconcile(id: number, draftId: number) {
  const client = useQueryClient();
  // A send whose outcome is not known yet. Sending the same object again keeps its lost answer.
  const unsure = useRef<ReconcileSend | null>(null);
  // Each key's expected snapshot, read when it first runs, so a resend repeats its body.
  const digests = useRef(new Map<string, string>());
  const forget = (key: string) => {
    unsure.current = null;
    digests.current.delete(key);
  };
  const here = useHere();
  const post = async ({ decisions, key }: ReconcileSend) => {
    let digest = digests.current.get(key);
    if (!digest) {
      const draft = client.getQueryData<PlanData>(planKey(id))?.draft?.workspace.draft;
      if (draft?.draft_id !== draftId) throw new Error("This draft is no longer open");
      digest = draft.snapshot_digest;
      digests.current.set(key, digest);
    }
    return writeCore(
      "reconcileDraft",
      { id, draft_id: draftId },
      { decisions, expected_snapshot_digest: digest },
      key,
    );
  };
  const mutation = useMutation({
    ...PLAN_NETWORK,
    scope: planScope(id),
    mutationKey: ["core", "plan-reconcile", id],
    ...whileHere(here, post, shouldRetryReconcile),
    // The selection changes the draft's snapshot digest; later writes must name the new one.
    // A Plan read still in flight began before the match, so it must not land over it.
    onSuccess: async (workspace: DraftWorkspace, { key }) => {
      forget(key);
      await client.cancelQueries({ queryKey: planKey(id) });
      client.setQueryData<PlanData>(planKey(id), (data) =>
        data?.draft?.workspace.draft.draft_id === draftId
          ? { ...data, draft: { ...data.draft, workspace } }
          : data,
      );
    },
    onError: (error, { key }) => {
      if (resendable(error)) return;
      forget(key);
      void client.invalidateQueries({ queryKey: planKey(id) });
    },
  });
  const send = (decisions: UnitDecision[], onSaved: (workspace: DraftWorkspace) => void) => {
    const again = JSON.stringify(unsure.current?.decisions) === JSON.stringify(decisions);
    if (!again) unsure.current = { decisions, key: newKey() };
    mutation.mutate(unsure.current!, { onSuccess: onSaved });
  };
  return { mutation, send };
}

/** Why the step's send is off, or null when it can run. */
function stepBlocked({
  offline,
  saving,
  checking,
  missing,
}: {
  offline: boolean;
  saving: boolean;
  checking: boolean;
  missing: number;
}): string | null {
  if (offline) return "Offline, so nothing can be saved.";
  if (saving) return "Saving the match.";
  if (checking) return "Checking what Accept would change.";
  if (missing > 0) return `Choose for ${plural(missing, "more Part")} first.`;
  return null;
}

/** A decision's identity, independent of key order. */
const decisionKey = (decision: UnitDecision) =>
  `${decision.kind}:${decision.target_draft_part_id}:${predecessorOf(decision) ?? ""}`;

const predecessorOf = (decision: UnitDecision) =>
  "predecessor_revision_part_id" in decision ? decision.predecessor_revision_part_id : null;

/**
 * One conflict: its question and a radio choice per decision. Two Parts cannot keep the
 * same printed units, so a predecessor another Part was given is off here.
 */
function ConflictChoice({
  workspace,
  conflict,
  chosen,
  onChoose,
}: {
  workspace: DraftWorkspace;
  conflict: UnitConflict;
  chosen: ReadonlyMap<number, UnitDecision>;
  onChoose: (decision: UnitDecision) => void;
}) {
  const options = conflictOptions(workspace, conflict);
  const target = conflict.target_draft_part_id;
  const question = conflictQuestion(workspace, conflict);
  if (options.length === 0) return <p className="pp-reconcile-note">{question}</p>;
  const taken = new Set(
    [...chosen].filter(([t]) => t !== target).map(([, decision]) => predecessorOf(decision)),
  );
  const picked = chosen.get(target);
  const current = picked ? decisionKey(picked) : null;
  return (
    <fieldset className="pp-reconcile-choice">
      <legend>{question}</legend>
      {options.map(({ label, decision }, index) => {
        const predecessor = predecessorOf(decision);
        const disabled = predecessor !== null && taken.has(predecessor);
        return (
          <label key={index}>
            <input
              type="radio"
              name={`reconcile-${target}`}
              checked={current === decisionKey(decision)}
              disabled={disabled}
              onChange={() => onChoose(decision)}
            />
            {label}
            {disabled && " Another Part keeps these."}
          </label>
        );
      })}
    </fieldset>
  );
}

type Reconcile = ReturnType<typeof useReconcile>;

function MatchProblem({ error }: { error: Error }) {
  const signedOut = useKeptPage() !== null;
  const isUnsure = resendable(error);
  return (
    <p role="alert" className="pp-field-error">
      {isUnsure ? "Match not confirmed: " : "Not matched: "}
      {/* A signed-out page sends no more, so it cannot check a match that got no answer. */}
      {isUnsure && signedOut
        ? "The core could not confirm the match. After you sign in, open Accept again: it asks only for a match that is still needed."
        : refusalText(error, "match")}
    </p>
  );
}

/**
 * The step the Accept gate shows when its preview answers `reconciliation_required`: the
 * printed units of the accepted Plan must be matched to this draft's Parts first. With
 * nothing for the user to decide, it sends the core's automatic match once on its own;
 * with conflicts, it asks each in plain words and sends the answers. Either way the gate
 * previews again only after the core saved the match.
 */
function ReconcileStep({
  workspace,
  reconcile,
  sent,
  checking,
  headingRef,
  onSend,
}: {
  workspace: DraftWorkspace;
  reconcile: Reconcile["mutation"];
  /** Whether a match was already sent from this gate. */
  sent: boolean;
  headingRef: (node: HTMLHeadingElement | null) => void;
  /** Whether the gate is previewing again after a match. */
  checking: boolean;
  onSend: (decisions: UnitDecision[]) => void;
}) {
  const offline = useConnection() === "offline";
  const headingId = useId();
  const reasonId = useId();
  const conflicts = unitConflicts(workspace);
  const [picked, setPicked] = useState<ReadonlyMap<number, UnitDecision>>(new Map());
  // A pick counts only while it is still one of its Part's current options: when a conflict
  // comes back with another kind or other candidates, the old answer is dropped and the
  // Part needs a fresh one, so Save never sends a choice the user cannot see.
  const chosen = new Map(
    [...picked].filter(([target, decision]) => {
      const conflict = conflicts.find((c) => c.target_draft_part_id === target);
      return (
        conflict !== undefined &&
        conflictOptions(workspace, conflict).some(
          (option) => decisionKey(option.decision) === decisionKey(decision),
        )
      );
    }),
  );
  const automatic = conflicts.length === 0;
  // A draft with nothing to decide is matched without asking, once per gate and only before
  // any other send, so the user's answers are never replaced. If the core still asks after
  // that, the user sends it again, so a core that keeps refusing is never written in a loop.
  const sentOnce = useRef(false);
  useEffect(() => {
    if (!automatic || sent || offline || sentOnce.current || reconcile.isPending) return;
    sentOnce.current = true;
    onSend([]);
  }, [automatic, sent, offline, reconcile.isPending, onSend]);

  const decidable = conflicts.filter((c) => conflictOptions(workspace, c).length > 0);
  const blocked = stepBlocked({
    offline,
    saving: reconcile.isPending,
    checking,
    missing: decidable.filter((c) => !chosen.has(c.target_draft_part_id)).length,
  });
  return (
    <section aria-labelledby={headingId} className="pp-gate-section pp-reconcile">
      <h3 id={headingId} ref={headingRef} tabIndex={-1}>
        Match printed units
      </h3>
      <p>
        Before Accept, the units already printed for the accepted Plan are matched to this draft's
        Parts, so finished prints stay counted. Nothing on the Build changes until you accept.
      </p>
      {automatic ? (
        <>
          {reconcile.isPending && <p role="status">Matching printed units to this draft.</p>}
          {sent && !checking && !reconcile.isPending && !reconcile.isError && (
            <p>The core still asks for the printed units to be matched. Match them again.</p>
          )}
        </>
      ) : (
        conflicts.map((conflict) => (
          <ConflictChoice
            key={`${conflict.kind}-${conflict.target_draft_part_id}`}
            workspace={workspace}
            conflict={conflict}
            chosen={chosen}
            onChoose={(decision) =>
              setPicked(new Map(picked).set(conflict.target_draft_part_id, decision))
            }
          />
        ))
      )}
      {reconcile.error && <MatchProblem error={reconcile.error} />}
      {/* The automatic match offers its button only once its own send has settled. */}
      {(!automatic || reconcile.isError || (sent && !reconcile.isPending && !checking)) && (
        <div className="pp-dialog-actions">
          <button
            type="button"
            className="pp-button"
            aria-disabled={blocked ? true : undefined}
            aria-describedby={blocked ? reasonId : undefined}
            onClick={() =>
              !blocked &&
              onSend(
                decidable
                  .map((c) => chosen.get(c.target_draft_part_id))
                  .filter((d): d is UnitDecision => d !== undefined),
              )
            }
          >
            {automatic
              ? "Match printed units"
              : decidable.length === 0
                ? "Start the match over"
                : "Save these choices"}
          </button>
          {blocked && (
            <span id={reasonId} className="pp-mutation-reason">
              {blocked}
            </span>
          )}
        </div>
      )}
    </section>
  );
}

/**
 * The Accept gate's match step. Accept previews only a draft whose printed units are
 * matched; until then the gate shows this step instead of the refusal, and Accept stays
 * off. After a match is saved the gate previews again, and once that preview loads,
 * focus moves to what the match did.
 */
export function useMatchStep(
  id: number,
  workspace: DraftWorkspace,
  preview: {
    error: Error | null;
    isError: boolean;
    isFetching: boolean;
    refetch: () => Promise<unknown>;
  },
  onMatched: () => void,
  /** Another draft replaced the one this gate is for, so nothing is matched any more. */
  replaced: boolean,
): { needed: boolean; step: ReactNode; done: ReactNode } {
  const reconcile = useReconcile(id, workspace.draft.draft_id);
  const [sent, setSent] = useState(false);
  const [matched, setMatched] = useState(false);
  // Where focus goes once the answer is on screen: the summary, or the step's questions.
  const focusNext = useRef<"done" | "step" | null>(null);
  const focusOn = (target: "done" | "step") => (node: HTMLElement | null) => {
    if (!node || focusNext.current !== target) return;
    focusNext.current = null;
    node.focus();
  };
  const needed =
    !replaced &&
    preview.error instanceof CoreError &&
    preview.error.code === "reconciliation_required";
  const send = (decisions: UnitDecision[]) => {
    setSent(true);
    reconcile.send(decisions, (saved) => {
      if (unitConflicts(saved).length > 0) {
        focusNext.current = "step";
        return;
      }
      setMatched(true);
      focusNext.current = "done";
      onMatched();
      void preview.refetch();
    });
  };
  const summary = workspace.reconciliation.kind === "ready" ? workspace.reconciliation : null;
  return {
    needed,
    step: needed && (
      <ReconcileStep
        workspace={workspace}
        reconcile={reconcile.mutation}
        sent={sent}
        checking={preview.isFetching}
        headingRef={focusOn("step")}
        onSend={send}
      />
    ),
    done: matched && summary && (
      <p ref={focusOn("done")} tabIndex={-1} role="status" className="pp-reconcile-done">
        Printed units matched: {plural(summary.reused_units, "unit")} kept,{" "}
        {plural(summary.new_units, "new unit")}, {plural(summary.surplus_units, "unit")} no longer
        needed.
      </p>
    ),
  };
}
