import { SignedOutNote } from "../auth/SignedOutNote";
import type {
  AcceptDraftReceipt,
  AcceptDraftRequest,
  DraftAcceptPreview,
  DraftWorkspace,
} from "@print-partner/rust-client";
import {
  useIsMutating,
  useMutation,
  useMutationState,
  useQuery,
  useQueryClient,
  type UseQueryResult,
} from "@tanstack/react-query";
import {
  memo,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
  type RefObject,
} from "react";
import { Link, useLocation, useNavigate } from "react-router";
import {
  CoreError,
  isSigningOut,
  onSignOutChange,
  RedirectedRead,
  RedirectedWrite,
  signedOut,
} from "../core/client";
import { KEEP_EDITS, keepEdits, sameWrite } from "../core/keepEdits";
import { useModule } from "../core/modules";
import { planScope } from "../core/planSaves";
import { proposalsQuery } from "../core/proposals";
import { rereadBuild } from "../core/reread";
import { readCore, writeCore } from "../core/rust";
import { useHere, whileHere } from "../core/whileHere";
import { isAutoRetryableResend, newKey, resendable } from "../core/writes";
import { Dialog } from "../frame/Dialog";
import { PointOfUseHelp } from "../frame/PointOfUseHelp";
import { useKeptPage } from "../frame/SignedOutBanner";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import { endPress } from "../frame/press";
import { queryScreenState } from "../screen/queryState";
import { NotFound } from "../screen/screens";
import { ModuleOff, MutationButton, ScreenTemplate } from "../screen/ScreenTemplate";
import { plural } from "../today/beds";
import { BuildTabs } from "./BuildWorkspace";
import { ExperimentOption, useHolders } from "./ExperimentOption";
import { planKey, useMatchStep } from "./PlanReconcile";
import {
  readPlanDraft,
  RefreshNotice,
  SOURCE_CHANGED,
  staleInputs,
  usePlanRefresh,
  type OpenPlan,
} from "./PlanRefresh";
import { DRAFT_OPEN, NO_DRAFT, PLATES_CLEARED } from "./planCopy";
import {
  acceptBody,
  previewsPlan,
  fieldName,
  fieldsOf,
  headerOf,
  identityOf,
  includeChoice,
  quantityChoice,
  quantityValue,
  refusalText,
  sameHeader,
  valueText,
  type BuildHeader,
  type HeaderFields,
  type PartView,
  type PlanChoice,
  type PlanData,
  type PreviewChanges,
} from "./plan";
import { VirtualizedPartsList } from "../screen/VirtualizedPartsList";
import {
  headerVersion,
  partsVersion,
  UnsavedNotes,
  useFailedEdits,
  useIsUnsure,
  useLeftOut,
  useOwner,
  useUnsavedEdits,
  type SentEdits,
  type SomeEdits,
  type Stopped,
  type Taken,
  type UnsavedEdits,
} from "./unsavedEdits";
import "./job-parts.css";

// History restores into the Plan cache by this key.
export { planKey };
const draftWriteKey = (id: number) => ["core", "plan-draft-write", id] as const;

/** The navigation state History hands the Plan tab after Restore as draft. */
export interface RestoredState {
  restored: { draftId: number; summary: string };
}

const restoredOf = (state: unknown): RestoredState["restored"] | null => {
  const restored = (state as Partial<RestoredState> | null)?.restored;
  return restored && typeof restored.draftId === "number" ? restored : null;
};

/**
 * The Build's header, the Accepted base and the open draft, if any. Every value the tab
 * shows comes from the Rust core; nothing here guesses the accepted Plan.
 */
export const planQuery = (id: number, selected?: RefObject<number | null>) => ({
  queryKey: planKey(id),
  queryFn: async ({ signal }: { signal: AbortSignal }): Promise<PlanData> => {
    const [drafts, { build, base }] = await Promise.all([
      readCore("listDrafts", { id }, signal, undefined, { rejectRedirect: true }),
      readCore("readBuildHeader", { id }, signal, undefined, { rejectRedirect: true }),
    ]);
    const opened = drafts.drafts.filter((d) => d.state === "open");
    // Another draft can have taken the selected one's place.
    const open = opened.find((d) => d.draft_id === selected?.current) ?? opened[0];
    if (!open) return { build, base, draft: null };
    const loaded = await readPlanDraft(id, open.draft_id, signal, { rejectRedirect: true });
    return loaded.draft.workspace.draft.state === "open"
      ? { ...loaded, base }
      : { build, base, draft: null };
  },
  retry: (failures: number, error: Error) =>
    !(error instanceof RedirectedRead) &&
    !(error instanceof CoreError && error.status === 404) &&
    failures < 3,
});

type PlanRead = ReturnType<typeof planQuery>;

export const shouldRetryDraftWrite = (failures: number, error: Error) =>
  !(error instanceof RedirectedWrite) && failures < 2 && isAutoRetryableResend(error);

export const shouldRetryAcceptDraft = (failures: number, error: Error) =>
  !(error instanceof RedirectedWrite) && failures < 2 && isAutoRetryableResend(error);

/** Longer than any Accept takes. Then the gate says that it cannot tell, and can send it again. */
export const ACCEPT_ANSWER_MS = 60_000;

/** How often the tab reads the Plan while it does not know what the last save left. */
const UNSURE_POLL_MS = 5_000;

/** How long a refresh of the Plan may take before the tab says that it shows an older one. */
export const REFRESH_ANSWER_MS = 15_000;

interface SentAccept {
  id: number;
  draftId: number;
  body: AcceptDraftRequest;
  key: string;
  /** The edits that the previewed draft holds. */
  holds: SomeEdits;
  /** Ends it, with its retries, when the same request is sent again. */
  stop: AbortController;
}

const previewKey = (id: number, draftId: number) => ["core", "accept-preview", id, draftId];

const sendAccept = ({ id, draftId, body, key, stop }: SentAccept) =>
  writeCore("acceptDraft", { id, draft_id: draftId }, body, key, stop.signal);

/** Whether `pending` has lasted `ms`, over every try and the time between them. */
function useOverdue(pending: boolean, ms: number) {
  const [overdue, setOverdue] = useState(false);
  useEffect(() => {
    if (!pending) return;
    const timer = setTimeout(() => setOverdue(true), ms);
    return () => {
      clearTimeout(timer);
      setOverdue(false);
    };
  }, [pending, ms]);
  return overdue;
}

/** The request that has had no answer for `ms`, over every try, however late this came on screen. */
function useHung(pending: { mutationId: number; submittedAt: number } | null, ms: number) {
  const [hung, setHung] = useState<number | null>(null);
  const { mutationId, submittedAt } = pending ?? {};
  useEffect(() => {
    if (mutationId === undefined || submittedAt === undefined) return;
    const left = Math.min(ms, submittedAt + ms - Date.now());
    const timer = setTimeout(() => setHung(mutationId), Math.max(0, left));
    return () => clearTimeout(timer);
  }, [mutationId, submittedAt, ms]);
  return mutationId !== undefined && hung === mutationId ? hung : null;
}

/** Draft writes run one at a time, each against the draft the last one left. */
function useDraftWrites(
  id: number,
  edits: UnsavedEdits,
  tab: {
    pinDraft: PinDraft;
    recovery: RefObject<OpenPlan | null>;
    markStale: (data: OpenPlan) => void;
    read: PlanRead;
  },
) {
  const { pinDraft, recovery, markStale, read } = tab;
  const client = useQueryClient();
  const latest = () => client.getQueryData<PlanData>(planKey(id));
  // A resend must repeat its first body: the core replays a key only for the same request.
  const bodies = useRef(new Map<string, unknown>());
  const once = <T,>(key: string, build: () => T): T => {
    if (!bodies.current.has(key)) bodies.current.set(key, build());
    return bodies.current.get(key) as T;
  };
  /**
   * The Plan as the last write left it, unless this save was made in another draft or value, or
   * waited behind one that failed.
   */
  const latestFor = (sent: SentEdits | undefined) => {
    const data = latest();
    if (!data) throw new Error("The Plan has not loaded yet");
    const stopped = sent && edits.stoppedBy(sent);
    if (stopped) throw notSentAfter(stopped);
    if (sent && !edits.start(sent, data)) throw refusedHere("draft_changed");
    return data;
  };
  /**
   * Reads the Plan before the next write in the queue goes. One try of its own, which no other
   * refresh joins or ends, so that the queue never waits for a retry: without an answer nothing
   * more is sent (`edits.doubt`), and the tab reads on.
   */
  const settle = async (key: string, error: Error | null) => {
    bodies.current.delete(key);
    if (recovery.current || isNotSentAfter(error)) return;
    await client.cancelQueries({ queryKey: planKey(id), exact: true });
    const settledAt = edits.now();
    try {
      const plan = await read.queryFn({ signal: AbortSignal.timeout(REFRESH_ANSWER_MS) });
      client.setQueryData(planKey(id), plan);
    } catch {
      if (edits.isReadSince(settledAt)) return;
      edits.doubt();
      // A refresh that is under way can hang as this read did, so it is not joined.
      await client.cancelQueries({ queryKey: planKey(id), exact: true });
      void client.prefetchQuery({ ...read, staleTime: 0 });
    }
  };
  const observed = async <T,>(data: PlanData, save: () => Promise<T>) => {
    try {
      return await save();
    } catch (error) {
      if (staleInputs(error) && data.draft && !recovery.current) {
        markStale({ ...data, draft: data.draft });
      }
      throw error;
    }
  };
  const retry = (failures: number, error: Error) =>
    !(error instanceof RedirectedWrite) &&
    !recovery.current &&
    shouldRetryDraftWrite(failures, error);
  const scope = planScope(id);
  const mutationKey = draftWriteKey(id);
  const failed = (error: Error, { sent }: PlanSave) => {
    if (sent) edits.failed(sent, resendable(error));
    // What was refused here never went out, and says nothing of the saves behind it.
    if (!isRefusedHere(error)) edits.stop(error);
  };
  const header = useMutation({
    scope,
    mutationKey,
    // A 401 keeps the page, so the typed edit stays on screen (`SignedOutNote`).
    meta: keepEdits(({ changes }: { changes: Partial<HeaderFields> }) => changes),
    // `changes` holds only the fields typed for this write. The rest come from the header
    // saved when the write starts, so a queued write never resends an older field value.
    mutationFn: ({ changes, key, sent }: PlanSave & { changes: Partial<HeaderFields> }) => {
      if (recovery.current) throw new Error(SOURCE_CHANGED);
      const { body, data } = once(key, () => {
        const data = latestFor(sent);
        const saved = data.draft?.header?.header ?? data.build;
        return {
          data,
          body: {
            expected_base: data.draft?.workspace.draft.base ?? data.base,
            expected_draft: data.draft ? identityOf(data.draft.workspace.draft) : null,
            expected_header_version: data.draft?.header?.header_version ?? null,
            header: headerOf({ ...fieldsOf(saved), ...changes }),
          },
        };
      });
      return observed(data, () => writeCore("saveDraftHeader", { id }, body, key));
    },
    retry,
    onSuccess: ({ header }, { sent }) => {
      edits.leftDraft(header.draft_id);
      if (sent) edits.saved(sent);
      pinDraft(header.draft_id, true);
    },
    onError: failed,
    onSettled: (_data, error, { key }) => settle(key, error),
  });
  const parts = useMutation({
    scope,
    mutationKey,
    meta: keepEdits(({ choice: { value, ...part } }: { choice: PlanChoice }) => ({
      [JSON.stringify(part)]: value,
    })),
    mutationFn: ({ choice, key, sent }: PartSave) => {
      if (recovery.current) throw new Error(SOURCE_CHANGED);
      const { body, data } = once(key, () => {
        const data = latestFor(sent);
        const { draft } = data;
        if (!draft) throw new Error("No draft is open");
        return {
          data,
          body: {
            decisions: [choice],
            expected_base: draft.workspace.draft.base,
            expected_draft: identityOf(draft.workspace.draft),
            remap_checkoff_links: false,
          },
        };
      });
      return observed(data, () => writeCore("autosaveDraft", { id }, body, key));
    },
    retry,
    // The next write in the queue names the draft this one left.
    onSuccess: ({ workspace }, { sent }) => {
      if (sent) edits.saved(sent);
      client.setQueryData<PlanData>(planKey(id), (data) =>
        data?.draft?.workspace.draft.draft_id === workspace.draft.draft_id
          ? { ...data, draft: { ...data.draft, workspace } }
          : data,
      );
    },
    onError: failed,
    onSettled: (_data, error, { key }) => settle(key, error),
  });
  /** Whether the Plan on screen is as the core has it, as far as this page knows. */
  const isPlanRead = () => {
    const read = client.getQueryState(planKey(id));
    return read?.status === "success" && read.fetchStatus === "idle" && !read.isInvalidated;
  };
  return { header, parts, mutationKey, isPlanRead };
}

/** The refusal of a save that is not sent, in words like the core's own. */
function refusedHere(code: "draft_changed" | "not_sent", cause?: Error) {
  const error = new CoreError(409, "drafts", undefined, code);
  error.problem = true;
  error.sent = false;
  error.cause = cause;
  return error;
}
const isRefusedHere = (error: Error) => error instanceof CoreError && !error.sent;
/** The refusal of a save that waited behind another. `reason` is what became of that one. */
const notSentAfter = ({ reason }: Stopped) => refusedHere("not_sent", reason);
const isNotSentAfter = (error: Error | null) =>
  error instanceof CoreError && error.code === "not_sent";
/** What the user is told of: the failure of the save that others waited behind. */
const rootOf = (error: Error | null) =>
  isNotSentAfter(error) && error?.cause instanceof Error ? error.cause : error;

/** One save of the Plan tab. Starting a draft carries no edit. */
interface PlanSave {
  key: string;
  sent?: SentEdits;
}

interface PartSave extends PlanSave {
  choice: PlanChoice;
}

type Writes = ReturnType<typeof useDraftWrites>;

const keyOf = (mutation: { state: { variables: unknown } }) =>
  (mutation.state.variables as { key?: string } | undefined)?.key;

/**
 * The draft writes sent with `keys` that have settled, and whether each failed: refused,
 * or its outcome never confirmed. A field that sent one keeps its value only when it failed.
 */
function useSettledWrites(writes: Writes, keys: readonly string[]) {
  return useMutationState({
    filters: {
      mutationKey: writes.mutationKey,
      predicate: (mutation) =>
        keys.includes(keyOf(mutation) ?? "") &&
        (mutation.state.status === "success" || mutation.state.status === "error"),
    },
    select: (mutation) => ({
      key: keyOf(mutation) ?? "",
      failed: mutation.state.status === "error",
    }),
  });
}

/** The browser's own words, such as "Failed to fetch", have no full stop. */
const sentence = (text: string) => (/[.!?]$/.test(text) ? text : `${text}.`);
const failureText = (error: Error) =>
  staleInputs(error) || error.message === SOURCE_CHANGED
    ? "Not saved. Your unsaved values are kept in this workspace."
    : `${resendable(error) ? "Save not confirmed" : "Not saved"}: ${sentence(refusalText(error, "save"))}`;

/**
 * Writes run one at a time, so the last sent is the last settled. A click that leaves a field can
 * send two in the same millisecond.
 */
function lastOf({ header, parts }: Writes) {
  const later =
    header.submittedAt - parts.submittedAt ||
    (header.variables?.sent?.at ?? 0) - (parts.variables?.sent?.at ?? 0);
  return later >= 0 ? header : parts;
}

/** What the last write did, and what earlier ones left unsaved, read out politely. */
function SaveStatus({
  writes,
  edits,
  plan,
  waits,
}: {
  writes: Writes;
  edits: UnsavedEdits;
  plan: PlanData;
  /** The fields have been read-only for a while, until the Plan has been read. */
  waits: boolean;
}) {
  const last = lastOf(writes);
  // A refusal goes once nothing of it is left to save. A 401 stays: it asks to sign in.
  const sent = last.variables?.sent;
  const error = rootOf(last.error);
  const failed = sent && !signedOut(error) && !edits.isLeft(sent, plan) ? null : error;
  const left = useFailedEdits(edits, plan);
  const namesOf = (some: typeof left) => some.map(({ name }) => name).join("; ");
  const refused = namesOf(left.filter(({ isUnsure }) => !isUnsure));
  const unsure = namesOf(left.filter(({ isUnsure }) => isUnsure));
  const lists = [refused && `Not saved: ${refused}.`, unsure && `Save not confirmed: ${unsure}.`]
    .filter(Boolean)
    .join(" ");
  const text =
    writes.header.isPending || writes.parts.isPending
      ? // Named at once, as the next edit of such a field replaces what is saved there by then.
        `Saving to the draft${lists && `. ${lists}`}`
      : failed
        ? `${failureText(failed)}${lists && ` ${lists}`}`
        : left.length > 0
          ? `${lists} Enter again what you still need.`
          : last.isSuccess
            ? "Saved to the draft. The Build changes only when you accept."
            : "";
  return (
    <p
      role="status"
      className="pp-save-status"
      data-failed={failed || left.length > 0 ? "" : undefined}
    >
      {failed && signedOut(failed) ? <SignedOutNote /> : text}
      {waits && ` ${UNREAD_REASON}`}
    </p>
  );
}

const UNREAD_REASON = "The Plan can be edited again once the core has answered with it.";
/** A read that is quicker than this is not worth a sentence. */
const UNREAD_NOTE_MS = 1_000;

const HEADER_FIELDS = [
  { field: "name", label: "Name", type: "text", orders: false },
  { field: "order_number", label: "Order number", type: "text", orders: true },
  { field: "customer", label: "Customer", type: "text", orders: true },
  { field: "due_date", label: "Due date", type: "date", orders: true },
] as const;

/** A header write not yet settled, and the values typed for it. */
interface HeldWrite {
  key: string;
  changes: Partial<HeaderFields>;
  sent: SentEdits;
}

const savedHeader = ({ draft, build }: PlanData) => draft?.header?.header ?? build;
/** `text` in `field`, as a save sends it. */
const sentAs = (header: BuildHeader, field: keyof HeaderFields, text: string) =>
  headerOf({ ...fieldsOf(header), [field]: text })[field];

const headerEdit = (field: keyof HeaderFields) => `header.${field}`;
/** `seen` is the header that the user has seen, and when the fields took it. */
const headerValue = (
  saved: BuildHeader,
  seen: { header: BuildHeader; at: number },
  field: keyof HeaderFields,
  text: string,
) => ({
  name: `${HEADER_FIELDS.find((known) => known.field === field)!.label}: ${text || "(blank)"}`,
  value: sentAs(saved, field, text),
  was: { value: seen.header[field], at: seen.at },
  read: (plan: PlanData) => savedHeader(plan)[field],
  version: headerVersion,
});

const carries = (write: HeldWrite, field: keyof HeaderFields) => field in write.changes;

/**
 * The header form. Each field saves to the draft when it loses focus or on Enter, and each
 * write carries only the fields typed since the last one. Once the draft writes settle, the
 * saved header replaces every field not typed since. A field whose write fails, even because
 * another window saved the same field, keeps its value. Only typing in that field again, or
 * Enter in it, sends it once more: a blur sends nothing but what was typed since the last try.
 */
function HeaderForm({
  data,
  writes,
  busy,
  locked,
  unsure,
  edits,
}: {
  data: PlanData;
  writes: Writes;
  busy: boolean;
  locked: boolean;
  /** `data` can be from before the last save, so the fields stay as they are, and read-only. */
  unsure: boolean;
  edits: UnsavedEdits;
}) {
  const saved = savedHeader(data);
  const [fields, setFields] = useState(() => fieldsOf(saved));
  // The Plan whose header the fields show, and whether they are to take a newer one.
  const [taken, setTaken] = useState(data);
  const [takenAt, setTakenAt] = useState(edits.now);
  const [isBehind, setIsBehind] = useState(false);
  const [typed, setTyped] = useState<ReadonlySet<keyof HeaderFields>>(new Set());
  // Header writes not yet settled, oldest first.
  const [held, setHeld] = useState<readonly HeldWrite[]>([]);
  const settled = useSettledWrites(
    writes,
    held.map((write) => write.key),
  );
  let kept = typed;
  if (settled.length > 0) {
    const failed = new Set(settled.filter((write) => write.failed).map((write) => write.key));
    const done = new Set(settled.map((write) => write.key));
    // A failed write's field keeps its text, unless a later write carries it.
    const restored = held.flatMap((write, i) =>
      failed.has(write.key)
        ? (Object.keys(write.changes) as (keyof HeaderFields)[]).filter(
            (f) => !held.slice(i + 1).some((later) => carries(later, f)),
          )
        : [],
    );
    kept = new Set([...typed, ...restored]);
    setHeld(held.filter((write) => !done.has(write.key)));
    setTyped(kept);
  }
  if (settled.length > 0 || isBehind || !sameHeader(saved, savedHeader(taken))) {
    if (busy || unsure) {
      if (!isBehind) setIsBehind(true);
    } else {
      const after = fieldsOf(saved);
      // A value that turns out to be saved is not kept over what is saved later.
      kept = new Set([...kept].filter((f) => edits.has(headerEdit(f))));
      setTyped(kept);
      setIsBehind(false);
      setTaken(data);
      setTakenAt(edits.now());
      setFields(
        Object.fromEntries(
          Object.entries(fields).map(([field, v]) => [
            field,
            kept.has(field as keyof HeaderFields) ? v : after[field as keyof HeaderFields],
          ]),
        ) as HeaderFields,
      );
    }
  } else if (taken !== data) setTaken(data);
  /** The Plan as far as the user has seen it. */
  const seen = isBehind ? taken : data;
  const seenHeader = { header: savedHeader(seen), at: takenAt };
  const [invalid, setInvalid] = useState(false);
  const offline = useConnection() === "offline";
  const orders = useModule("orders");
  const ids = { form: useId(), reason: useId(), name: useId() };
  const owner = useOwner(edits);
  /** Whether the text differs from what the field will hold without a write of it. */
  const differs = (field: keyof HeaderFields, text: string) => {
    const base = fieldsOf(saved);
    const value = (text: string) => sentAs(saved, field, text);
    // The latest unsettled write's value for it, or else the saved value.
    const last = held.findLast((write) => carries(write, field));
    // What is saved is not known until the Plan has been read again.
    if (last && edits.hasFailed(last.sent)) return true;
    return value(text) !== value(last?.changes[field] ?? base[field]);
  };
  /** `field` is the one the user left, or pressed Enter in. */
  const commit = (field: keyof HeaderFields, pressed: boolean) => {
    const header = headerOf(fields);
    setInvalid(header.name === "");
    if (header.name === "" || locked) return;
    if (offline || unsure) return typed.forEach((f) => edits.leftUnsaved(headerEdit(f)));
    const going = [...typed].filter(
      (f) => edits.isTyped(headerEdit(f)) || (pressed && f === field),
    );
    if (going.length === 0) return;
    const changed = going.filter((f) => differs(f, fields[f]));
    for (const f of going) {
      if (!changed.includes(f)) edits.clear(headerEdit(f), writes.isPlanRead());
    }
    // A field set back stays as it is until it is known that the core holds its value.
    setTyped(new Set([...typed].filter((f) => !changed.includes(f) && edits.has(headerEdit(f)))));
    if (changed.length === 0) return;
    const key = newKey();
    const changes: Partial<HeaderFields> = Object.fromEntries(changed.map((f) => [f, fields[f]]));
    const values = Object.fromEntries(
      changed.map((f) => [headerEdit(f), headerValue(saved, seenHeader, f, fields[f])]),
    );
    const sent = edits.send(owner, seen, values);
    setHeld([...held, { key, changes, sent }]);
    writes.header.mutate({ changes, key, sent });
  };
  return (
    <section aria-labelledby={ids.form} className="pp-plan-header">
      <h2 id={ids.form}>Name and order</h2>
      <div className="pp-fields">
        {HEADER_FIELDS.filter((f) => !f.orders || orders?.state !== "off").map((f) => (
          <label key={f.field} className="pp-field">
            <span>{f.label}</span>
            <input
              type={f.type}
              value={fields[f.field]}
              readOnly={offline || locked || unsure}
              aria-invalid={f.field === "name" && invalid ? true : undefined}
              aria-describedby={
                [offline && ids.reason, f.field === "name" && invalid && ids.name]
                  .filter(Boolean)
                  .join(" ") || undefined
              }
              onChange={(event) => {
                setFields({ ...fields, [f.field]: event.target.value });
                setTyped(new Set(typed).add(f.field));
                const value = headerValue(saved, seenHeader, f.field, event.target.value);
                edits.type(owner, headerEdit(f.field), value, seen);
              }}
              onBlur={() => commit(f.field, false)}
              onKeyDown={(event) => event.key === "Enter" && commit(f.field, true)}
            />
          </label>
        ))}
      </div>
      {invalid && (
        <p id={ids.name} className="pp-field-error">
          A Build needs a name.
        </p>
      )}
      {offline && (
        <p id={ids.reason} className="pp-mutation-reason">
          {OFFLINE_REASON}
        </p>
      )}
      {orders?.state === "off" && (
        <ModuleOff
          module="Orders"
          wouldShow="the order number, customer and due date"
          where="this form"
        />
      )}
    </section>
  );
}

const quantityText = (part: PartView) => part.quantity_override?.toString() ?? "";

/**
 * A Part's quantity field. It shows the saved quantity, except text typed since the last
 * save was sent, or sent by a save that failed, even because another window saved this
 * Part: the field keeps that text, and only typing in it again, or Enter, sends it once more.
 */
function useQuantityField(
  part: PartView,
  writes: Writes,
  queued: PlanChoice | undefined,
  locked: boolean,
  on: {
    /** Nothing can be saved for now, so what was typed is named and not sent. */
    isHeld: boolean;
    /** `was` is the saved quantity as far as the user has seen it. */
    save: (choice: PlanChoice, was: Taken<number | null>) => string;
    type: (text: string, was: Taken<number | null>) => void;
    /** The moment, for `was`. */
    now: () => number;
    /** Nothing typed is left to save. */
    clear: () => void;
    /** The user left the field while nothing could be saved. */
    leftUnsaved: () => void;
    /** Whether the core has already refused `queued`, or never confirmed it. */
    hasFailed: () => boolean;
    /** Whether the user typed since the last save. */
    isTyped: () => boolean;
    /** Whether what the field keeps is not known to be saved. */
    isUnsaved: () => boolean;
  },
) {
  const [text, setText] = useState(() => quantityText(part));
  // The saved quantity the field last took, and whether it is to take a newer one.
  const [taken, setTaken] = useState(() => ({ value: part.quantity_override, at: on.now() }));
  const [isBehind, setIsBehind] = useState(false);
  const [edited, setEdited] = useState(false);
  const [sentKey, setSentKey] = useState<string | null>(null);
  const [settled] = useSettledWrites(writes, sentKey === null ? [] : [sentKey]);
  if (settled) {
    setSentKey(null);
    if (settled.failed) setEdited(true);
  }
  if (settled || isBehind || part.quantity_override !== taken.value) {
    if (queued) {
      if (!isBehind) setIsBehind(true);
    } else {
      setIsBehind(false);
      setTaken({ value: part.quantity_override, at: on.now() });
      // A value that turns out to be saved is not kept over what is saved later.
      const unsaved = on.isUnsaved();
      if (!unsaved) setEdited(false);
      if (!unsaved || (!edited && !settled?.failed)) setText(quantityText(part));
    }
  }
  const [invalid, setInvalid] = useState(false);
  /** What the field will hold without a write of its text. */
  const expected = queued?.kind === "set_quantity_override" ? queued.value : part.quantity_override;
  return {
    text,
    invalid,
    type: (value: string) => {
      setText(value);
      setEdited(true);
      on.type(value, taken);
    },
    commit: (pressed: boolean) => {
      const value = quantityValue(text);
      setInvalid(value === "invalid");
      if (value === "invalid" || locked || !edited) return;
      if (on.isHeld) return on.leftUnsaved();
      // A blur with nothing typed since the last write sends nothing.
      if (!pressed && !on.isTyped()) return;
      // After a failed save, what is saved is not known until the Plan has been read again.
      if (value === expected && !on.hasFailed()) {
        on.clear();
        return setEdited(on.isUnsaved());
      }
      setEdited(false);
      setSentKey(on.save(quantityChoice(part, value), taken));
    },
  };
}

/**
 * One Part row: whether it is included and its quantity override. While an Included save
 * is queued or running, the box shows its value, and the next click toggles from that.
 */
function useIncludedField(
  part: PartView,
  writes: Writes,
  queued: PlanChoice | undefined,
  save: (choice: PlanChoice) => string,
) {
  const included = queued?.kind === "set_included" ? queued.value : part.included;
  const [last, setLast] = useState<{ key: string; value: boolean } | null>(null);
  const [unsaved, setUnsaved] = useState<string | null>(null);
  const [settled] = useSettledWrites(writes, last ? [last.key] : []);
  if (last && settled) {
    setLast(null);
    setUnsaved(settled.failed ? (last.value ? "Include" : "Exclude") : null);
  }
  return {
    included,
    unsaved,
    toggle: () => setLast({ key: save(includeChoice(part, !included)), value: !included }),
  };
}

const choiceEdit = ({ kind, target }: PlanChoice) => JSON.stringify([kind, target]);
const partIn = ({ draft }: PlanData, { target }: PlanChoice) => {
  const wanted = JSON.stringify(target);
  return draft?.workspace.parts.find(
    (part) => JSON.stringify(includeChoice(part, true).target) === wanted,
  );
};
const quantityEdit = (part: PartView, text: string, was: Taken) => ({
  name: `${part.relative_path} quantity: ${text || "(from Source)"}`,
  value: quantityValue(text),
  was,
  read: (plan: PlanData) => partIn(plan, quantityChoice(part, null))?.quantity_override,
  version: partsVersion,
});
const choiceValue = (part: PartView, choice: PlanChoice, was: Taken) =>
  choice.kind === "set_included"
    ? {
        name: `${part.relative_path}: ${choice.value ? "Include" : "Exclude"}`,
        value: choice.value,
        was,
        read: (plan: PlanData) => partIn(plan, choice)?.included,
        version: partsVersion,
      }
    : quantityEdit(part, choice.value?.toString() ?? "", was);

function PartRow({
  part,
  seen,
  writes,
  reasonId,
  locked,
  unsure,
  edits,
}: {
  part: PartView;
  /** The Plan on screen. A ref, so that a new one does not render every row again. */
  seen: RefObject<PlanData>;
  writes: Writes;
  reasonId: string;
  locked: boolean;
  unsure: boolean;
  edits: UnsavedEdits;
}) {
  const offline = useConnection() === "offline";
  const target = JSON.stringify(includeChoice(part, true).target);
  const pending = useMutationState({
    filters: { mutationKey: writes.mutationKey, status: "pending" },
    select: (mutation) => mutation.state.variables as Partial<PartSave> | undefined,
  }).filter((save) => save?.choice && JSON.stringify(save.choice.target) === target);
  const queued = (kind: PlanChoice["kind"]) =>
    pending.findLast((save) => save?.choice?.kind === kind);
  const errorId = useId();
  const owner = useOwner(edits);
  const save = (choice: PlanChoice, was: Taken = { value: part.included, at: edits.now() }) => {
    const key = newKey();
    const sent = edits.send(owner, seen.current, {
      [choiceEdit(choice)]: choiceValue(part, choice, was),
    });
    writes.parts.mutate({ choice, key, sent });
    return key;
  };
  const queuedQuantity = queued("set_quantity_override");
  const quantityField = choiceEdit(quantityChoice(part, null));
  const isHeld = offline || unsure;
  const quantity = useQuantityField(part, writes, queuedQuantity?.choice, locked, {
    isHeld,
    save,
    now: edits.now,
    type: (text, was) =>
      edits.type(owner, quantityField, quantityEdit(part, text, was), seen.current),
    clear: () => edits.clear(quantityField, writes.isPlanRead()),
    leftUnsaved: () => edits.leftUnsaved(quantityField),
    hasFailed: () => Boolean(queuedQuantity?.sent && edits.hasFailed(queuedQuantity.sent)),
    isUnsaved: () => edits.has(quantityField),
    isTyped: () => edits.isTyped(quantityField),
  });
  const included = useIncludedField(part, writes, queued("set_included")?.choice, save);
  return (
    <tr>
      <th scope="row">
        {part.filename}
        <span className="pp-muted pp-path">{part.relative_path}</span>
      </th>
      <td data-label="Layer">{part.source_layer}</td>
      <td data-label="Included">
        <input
          type="checkbox"
          checked={included.included}
          aria-label={`Include ${part.filename}`}
          aria-disabled={isHeld || locked || undefined}
          aria-describedby={offline ? reasonId : undefined}
          onChange={() => {
            if (isHeld || locked) return;
            included.toggle();
          }}
        />
        {locked && included.unsaved && (
          <span className="pp-field-error">Unsaved: {included.unsaved}</span>
        )}
      </td>
      <td data-label="Quantity">
        <input
          className="pp-quantity num"
          inputMode="numeric"
          value={quantity.text}
          placeholder={String(part.quantity_inferred)}
          readOnly={isHeld || locked}
          aria-label={`Quantity of ${part.filename}, blank for ${part.quantity_inferred} from the Source`}
          aria-invalid={quantity.invalid || undefined}
          aria-describedby={
            [quantity.invalid && errorId, offline && reasonId].filter(Boolean).join(" ") ||
            undefined
          }
          onChange={(event) => quantity.type(event.target.value)}
          onBlur={() => quantity.commit(false)}
          onKeyDown={(event) => event.key === "Enter" && quantity.commit(true)}
        />
        {quantity.invalid && (
          <span id={errorId} className="pp-field-error">
            A whole number from 1 to 10,000, or blank.
          </span>
        )}
      </td>
    </tr>
  );
}

const MemoPartRow = memo(
  PartRow,
  (previous, next) =>
    previous.part === next.part &&
    previous.writes.parts.mutate === next.writes.parts.mutate &&
    previous.writes.mutationKey[0] === next.writes.mutationKey[0] &&
    previous.writes.mutationKey[1] === next.writes.mutationKey[1] &&
    previous.writes.mutationKey[2] === next.writes.mutationKey[2] &&
    previous.reasonId === next.reasonId &&
    previous.locked === next.locked &&
    previous.unsure === next.unsure &&
    previous.edits === next.edits,
);

function PartsTable({
  parts,
  data,
  writes,
  locked,
  unsure,
  edits,
}: {
  parts: PartView[];
  data: PlanData;
  writes: Writes;
  locked: boolean;
  unsure: boolean;
  edits: UnsavedEdits;
}) {
  const headingId = useId();
  const reasonId = useId();
  const seen = useRef(data);
  useLayoutEffect(() => {
    seen.current = data;
  }, [data]);
  const offline = useConnection() === "offline";
  if (parts.length === 0) return <p>This draft has no Parts.</p>;
  return (
    <section aria-labelledby={headingId}>
      <h2 id={headingId}>Parts</h2>
      {offline && (
        <p id={reasonId} className="pp-mutation-reason">
          {OFFLINE_REASON}
        </p>
      )}
      <table className="pp-plan-parts">
        <thead>
          <tr>
            <th scope="col">Part</th>
            <th scope="col">Layer</th>
            <th scope="col">Included</th>
            <th scope="col">Quantity</th>
          </tr>
        </thead>
        <VirtualizedPartsList
          as="tbody"
          columns={4}
          items={parts}
          getKey={(part) => part.draft_part_id}
          renderItem={(part) => (
            <MemoPartRow
              part={part}
              seen={seen}
              writes={writes}
              reasonId={reasonId}
              locked={locked}
              unsure={unsure}
              edits={edits}
            />
          )}
        />
      </table>
    </section>
  );
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  const id = useId();
  return (
    <section aria-labelledby={id} className="pp-gate-section">
      <h3 id={id}>{title}</h3>
      {children}
    </section>
  );
}

function List({ items, none }: { items: string[]; none: string }) {
  if (items.length === 0) return <p className="pp-muted">{none}</p>;
  return (
    <ul>
      {items.map((item, index) => (
        <li key={index}>{item}</li>
      ))}
    </ul>
  );
}

/**
 * What changes on the Parts. A typed quantity changes two fields, the one typed and the one that
 * counts, and only the second is shown when it changes: a typed quantity can be none.
 */
function partChanges(fields: PreviewChanges["fields"]) {
  const counted = new Set(
    fields.filter((c) => c.field === "quantity_effective").map((c) => c.draft_part_id),
  );
  return fields.filter((c) => c.field !== "quantity_override" || !counted.has(c.draft_part_id));
}

/** Everything Accept would change, in the order the user checks it. */
function Changes({ changes }: { changes: PreviewChanges }) {
  const units = changes.required_units;
  return (
    <>
      {changes.header.length > 0 && (
        <Section title="Name and order">
          <table className="pp-gate-header">
            <thead>
              <tr>
                <th scope="col">Field</th>
                <th scope="col">Now</th>
                <th scope="col">After Accept</th>
              </tr>
            </thead>
            <tbody>
              {changes.header.map((change) => (
                <tr key={change.field}>
                  <th scope="row">{fieldName(change.field)}</th>
                  <td>{valueText(change.old)}</td>
                  <td>{valueText(change.new)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </Section>
      )}
      <Section title="Parts">
        <List
          none="No Part changes."
          items={[
            ...partChanges(changes.fields).map(
              (c) =>
                `${c.filename}: ${fieldName(c.field)} ${valueText(c.old)} to ${valueText(c.new)}`,
            ),
            ...changes.parts_added.map(
              (p) => `${p.filename}: added, quantity ${p.quantity_effective}`,
            ),
            ...changes.parts_removed.map((p) => `${p.filename}: removed`),
            ...changes.inputs.map(
              (c) =>
                `Source ${c.source_id}: ${fieldName(c.field)} ${valueText(c.old)} to ${valueText(c.new)}`,
            ),
          ]}
        />
      </Section>
      <Section title="Printed units affected">
        <List
          none="No printed units are affected."
          items={units.printed_affected.map(
            (u) =>
              `${u.filename}, unit ${u.unit_index + 1}: printed${u.assembled ? " and assembled" : ""}`,
          )}
        />
        {(units.added.length > 0 || units.removed.length > 0) && (
          <p>
            {plural(units.added.length, "unit")} added, {plural(units.removed.length, "unit")}{" "}
            removed.
          </p>
        )}
      </Section>
      <Section title="Plates">
        <List
          none="No plates change."
          items={changes.plates.cleared.map(
            (p) =>
              `Plate ${p.ordinal} on ${p.printer_name} is cleared (${plural(p.unit_count, "unit")})`,
          )}
        />
        {changes.plates.cleared.length > 0 && <p>{PLATES_CLEARED}</p>}
      </Section>
      <Section title="Stock">
        {changes.stock.kind === "off" ? (
          <p className="pp-muted">Spoolman is off, so stock impact is not checked.</p>
        ) : (
          <List
            none="No spool changes."
            items={changes.stock.spools.map(
              (s) =>
                `Spool ${s.spool_id}: ${s.unprinted_before} unprinted units to ${s.unprinted_after}`,
            )}
          />
        )}
      </Section>
      <Section title="Duplicate orders">
        <List
          none="No other Build has this order number."
          items={changes.duplicate_orders.map(
            (d) => `Order ${d.order_number} is also on ${d.name}`,
          )}
        />
      </Section>
    </>
  );
}

/** Why Accept is off, or null when it can run. */
function acceptBlocked(preview: DraftAcceptPreview | undefined, offline: boolean): string | null {
  if (offline) return OFFLINE_REASON;
  if (!preview) return "The preview has not loaded yet.";
  if (preview.kind !== "changed") return null;
  const { blocked_by, production } = preview.changes;
  if (blocked_by.length > 0) {
    const kinds = blocked_by.map((b) => b.kind.replaceAll("_", " "));
    return `Accept waits for running work to finish: ${kinds.join(", ")}.`;
  }
  if (production) {
    const links = plural(production.checkoff_link_count, "checkoff link");
    const sends = plural(production.send_queue_item_count, "queued send");
    return `Accept is off while ${links} and ${sends} point at this Plan. Finish or clear them first.`;
  }
  return null;
}

/** Why the gate's Accept is off, or null when it can run. */
function gateBlocked({
  replaced,
  leftOut,
  preview,
  data,
  unread,
  needsMatch,
  offline,
  signedOut,
  accepting,
  isEarlier,
}: {
  replaced: boolean;
  /** Edits are not saved, and the user has not chosen to go on without them. */
  leftOut: boolean;
  preview: { isError: boolean; isFetching: boolean };
  /** The Plan that the list of edits is about could not be read. */
  unread: boolean;
  data: DraftAcceptPreview | undefined;
  needsMatch: boolean;
  offline: boolean;
  /** The page is only to copy from, so no check it could name can be made here. */
  signedOut: boolean;
  accepting: boolean;
  /** The Accept that runs was pressed in a gate that has been closed since. */
  isEarlier: boolean;
}): string | null {
  if (signedOut) return "You were signed out.";
  if (replaced) return accepting ? "Accepting." : "This draft is no longer open.";
  if (!offline && needsMatch) return "Match the printed units first.";
  if (!offline && preview.isError) return "The preview failed. Check again before you accept.";
  const reason = acceptBlocked(data, offline);
  if (reason) return reason;
  if (isEarlier) return "The Accept you pressed before has no answer yet.";
  if (accepting) return "Accepting.";
  if (unread) return "The Plan could not be read. Check again before you accept.";
  if (preview.isFetching) return "Checking what Accept would change.";
  return leftOut ? "Save the edits named above, or go on without them." : null;
}

/** What Accept would change, or the step or refusal that comes before that. */
function GatePreview({
  preview,
  data,
  match,
}: {
  preview: UseQueryResult<DraftAcceptPreview>;
  data: DraftAcceptPreview | undefined;
  match: ReturnType<typeof useMatchStep>;
}) {
  const refused = match.needed ? null : preview.error;
  const holders = useHolders(data, preview.error);
  const holding = JSON.stringify(holders);
  // Start can now be for another Build, or name, than it showed when a press on it began.
  useLayoutEffect(endPress, [holding]);
  // What a preview lists is above the experiment. When it is back after a failed preview, it can
  // push the name being typed out of view. While it stays, the user may have scrolled up to it.
  const listed = data !== undefined;
  useLayoutEffect(() => {
    const focused = document.activeElement;
    if (listed && focused?.closest(".pp-experiment")) focused.scrollIntoView({ block: "nearest" });
  }, [listed]);
  return (
    <>
      {preview.isPending && <p role="status">Checking what Accept would change.</p>}
      {match.step}
      {refused && (
        <div role="alert" className="pp-banner" data-kind="error">
          <p>{refusalText(refused)}</p>
          <button type="button" className="pp-button" onClick={() => void preview.refetch()}>
            Check again
          </button>
        </div>
      )}
      {data && (
        <>
          {match.done}
          <p className="pp-gate-snapshot">{data.snapshot.detail}</p>
          {data.kind === "no_change" ? (
            <p>Accepting changes nothing in the Plan.</p>
          ) : (
            <Changes changes={data.changes} />
          )}
        </>
      )}
      {holders.length > 0 && <ExperimentOption holders={holders} />}
    </>
  );
}

/** What came of the last Accept or Stage for Apply. An Accept that worked closes the gate. */
function GateOutcome({
  canAsk,
  accept,
  stage,
}: {
  /** Accept can be pressed again, to find out what became of the last one. */
  canAsk: boolean;
  /** Null once the draft is known to be accepted. */
  accept: { error: Error | null; overdue: boolean } | null;
  stage: { error: Error | null; isSuccess: boolean };
}) {
  // This page sends no more, and signing in loads the app afresh, without the key that makes a
  // second Accept safe.
  const signedOut = useKeptPage() !== null;
  const isUnsure = !canAsk && Boolean(accept?.error && resendable(accept.error));
  return (
    <>
      {accept?.overdue && (
        <p role="alert" className="pp-field-error">
          The core has not answered yet, so it is not known whether Accept went through.{" "}
          {canAsk
            ? "Press Accept again to check, or wait for the answer; it will not accept twice. "
            : "This still waits for the answer. "}
          History lists every accepted revision.
        </p>
      )}
      {accept?.error && (
        <p role="alert" className="pp-field-error">
          {isUnsure
            ? `The core could not confirm whether Accept went through. ${signedOut ? "After you sign in, look in History before you accept again: it" : "History"} lists every accepted revision.`
            : refusalText(accept.error, "accept")}
        </p>
      )}
      {stage.error && (
        <p role="alert" className="pp-field-error">
          {refusalText(stage.error)}
        </p>
      )}
      {stage.isSuccess && (
        <p role="status">
          Proposal staged.{" "}
          <Link to="/apply" className="pp-link">
            Open Apply
          </Link>
          .
        </p>
      )}
    </>
  );
}

/**
 * One Accept of a draft at a time, also when the gate is closed and opened again. `send` is for a
 * press: it sends the preview on screen, unless an earlier Accept has no definite answer yet. That
 * one is then sent again as it was, in place of the first: the core replays its receipt, or accepts
 * or refuses what the user saw then. Only a refusal ends it. `forgetRefusal` leaves an Accept that
 * is not settled, and what the gate says about it, as they are.
 */
function useAccept(
  id: number,
  draftId: number,
  onAccepted: (receipt: AcceptDraftReceipt, sent: SentAccept) => void,
) {
  const client = useQueryClient();
  const here = useHere();
  const mutationKey = ["core", "accept-draft", id, draftId];
  const accept = useMutation({
    mutationKey,
    // The next gate of this draft needs the last request, however late it opens.
    gcTime: Infinity,
    // A second press sends the same body again, with a `stop` of its own.
    meta: sameWrite(({ body }: SentAccept) => body),
    // Every try sends what was on screen when the user pressed Accept.
    ...whileHere(here, sendAccept, shouldRetryAcceptDraft),
    onSuccess: onAccepted,
    onError: (error) => {
      // This gate is gone and cannot say what happened, so the Plan tab must show it.
      if (!here.current) void rereadBuild(client, id);
      // The next Accept is a new request, for a new preview.
      if (!resendable(error)) {
        void client.invalidateQueries({ queryKey: previewKey(id, draftId) });
      }
    },
  });
  // From the cache and not from `accept`, which knows only what this gate sent.
  const every = useMutationState({
    filters: { mutationKey },
    select: ({ mutationId, state: { status, error, submittedAt } }) => ({
      mutationId,
      status,
      error,
      submittedAt,
    }),
  });
  const last = every.at(-1);
  const pending = last?.status === "pending" ? last : null;
  const hung = useHung(pending, ACCEPT_ANSWER_MS);
  const refusal = last?.error && !resendable(last.error) ? last.mutationId : null;
  // A refusal from before this gate opened is not about what it shows.
  const [forgotten, setForgotten] = useState(refusal);
  const send = (previewed: DraftAcceptPreview, holds: SomeEdits) => {
    // The cache knows of a first press before it is on screen.
    const before = client.getMutationCache().findAll({ mutationKey }).at(-1);
    const { status, error } = before?.state ?? {};
    const isHung = before !== undefined && before.mutationId === hung;
    if (status === "success" || (status === "pending" && !isHung)) return;
    const again =
      isHung || (error && resendable(error)) ? (before!.state.variables as SentAccept) : null;
    const next = again ?? { id, draftId, body: acceptBody(previewed), key: newKey(), holds };
    accept.mutate({ ...next, stop: new AbortController() });
    // Else it could still go out by itself once the core has refused this one.
    again?.stop.abort();
  };
  const isPending = pending !== null && hung === null;
  return {
    /** A press waits for the one before. That one can hang, and then the same can be sent again. */
    isPending,
    overdue: hung !== null,
    /** The Accept that is waiting was sent before this gate opened. */
    isEarlier: isPending && !accept.isPending,
    /** It is so before the Plan has been read again, too. */
    isAccepted: last?.status === "success",
    error: last?.mutationId === forgotten ? null : (last?.error ?? null),
    send,
    forgetRefusal: () => setForgotten(refusal),
  };
}

function NoLongerOpen({ isAccepted }: { isAccepted: boolean }) {
  return (
    <p role="alert" className="pp-banner" data-kind="stale">
      {isAccepted
        ? "This draft was accepted."
        : "This draft is no longer open: it was accepted, or another one took its place."}{" "}
      Close this and review the Plan as it is now.
    </p>
  );
}

/** Whether the core knows that the draft was accepted, as when the answer to that was lost. */
function useIsUsed(id: number, previewError: Error | null) {
  const client = useQueryClient();
  const isUsed = previewError instanceof CoreError && previewError.code === "already_applied";
  useEffect(() => {
    if (isUsed) void rereadBuild(client, id);
  }, [isUsed, client, id]);
  return isUsed;
}

/**
 * The Accept gate: previews old against new through Accept's own checks, says that a
 * snapshot is saved first, and accepts exactly the revision it previewed. It belongs to the
 * draft it was opened for: once that one is `replaced`, it sends nothing more by itself.
 */
function AcceptGate({
  id,
  workspace,
  replaced: isReplaced,
  edits,
  plan,
  planError,
  restoredFrom,
  onClose,
  onAccepted,
}: {
  id: number;
  workspace: DraftWorkspace;
  replaced: boolean;
  edits: UnsavedEdits;
  plan: PlanData;
  /** Why the last read of the Plan failed, until one works. */
  planError: Error | null;
  /** The snapshot this draft restores, when History opened the gate. */
  restoredFrom: string | null;
  onClose: () => void;
  onAccepted: (receipt: AcceptDraftReceipt) => void;
}) {
  const offline = useConnection() === "offline";
  const client = useQueryClient();
  const draftId = workspace.draft.draft_id;
  const reasonId = useId();
  const preview = useQuery({
    queryKey: previewKey(id, draftId),
    queryFn: ({ signal }) =>
      readCore("previewDraftAccept", { id, draft_id: draftId }, signal, undefined, {
        rejectRedirect: true,
      }),
    staleTime: 0,
    gcTime: 0,
    retry: false,
  });
  const accept = useAccept(id, draftId, (receipt, { holds }) => {
    // This looks at every edit, those that the draft held too.
    onAccepted(receipt);
    const { revision_id, plan_version } = receipt;
    edits.published(draftId, { revision_id, plan_version }, holds);
  });
  const isUsed = useIsUsed(id, preview.error);
  const isAccepted = accept.isAccepted || isUsed;
  const replaced = isReplaced || isAccepted;
  const stage = useMutation({
    mutationFn: (previewed: DraftAcceptPreview) =>
      writeCore("stageDraftProposal", { id, draft_id: draftId }, acceptBody(previewed)),
    retry: false,
    onSettled: () => client.invalidateQueries({ queryKey: proposalsQuery.queryKey }),
  });
  // A failed re-preview keeps the old data; that preview is no longer what Accept checks.
  const data = preview.isError ? undefined : preview.data;
  // A match clears the last Accept refusal; the next Accept answers against a new preview.
  const match = useMatchStep(id, workspace, preview, accept.forgetRefusal, replaced);
  // An answer can put Accept, or a link, where the button that asked for it was. A new preview
  // is not what a press that began before it, such as Space held on Accept, was for.
  useLayoutEffect(endPress, [match.needed, data, stage.isSuccess]);
  const leftOut = useLeftOut(edits, plan);
  // The list says what `plan` lacks, so it holds for Accept only when that is what was previewed.
  // Another window can have saved, or saved over, an edit between the two reads.
  const apart = edits.all().size > 0 && data !== undefined && !previewsPlan(data, plan);
  const unread = apart && planError !== null;
  const { refetch } = preview;
  const readBoth = useCallback(() => {
    void client.invalidateQueries({ queryKey: planKey(id) });
    void refetch();
  }, [client, id, refetch]);
  useEffect(() => {
    if (apart && !replaced) readBoth();
  }, [apart, replaced, data, plan, readBoth]);
  const blocked = gateBlocked({
    replaced,
    leftOut: leftOut.waiting,
    preview: { isError: preview.isError, isFetching: preview.isFetching || apart },
    unread,
    data,
    needsMatch: match.needed,
    offline,
    signedOut: useKeptPage() !== null,
    accepting: (accept.isPending && !isAccepted) || stage.isPending,
    isEarlier: accept.isEarlier,
  });
  return (
    <Dialog title="Accept this draft" onClose={onClose} className="pp-gate">
      {restoredFrom && (
        <p className="pp-gate-restored">
          This draft restores {restoredFrom}. Accepting publishes that Plan. Printed units and
          printer commands stay as they are.
        </p>
      )}
      {replaced ? (
        <NoLongerOpen isAccepted={isAccepted} />
      ) : (
        <>
          {leftOut.warning}
          {unread && (
            <div role="alert" className="pp-banner" data-kind="error">
              <p>
                The Plan could not be read, so it is not known which of your edits this Accept
                holds. {refusalText(planError)}
              </p>
              <button type="button" className="pp-button" onClick={readBoth}>
                Check again
              </button>
            </div>
          )}
          <GatePreview preview={preview} data={data} match={match} />
        </>
      )}
      <GateOutcome canAsk={blocked === null} accept={isAccepted ? null : accept} stage={stage} />
      <div className="pp-dialog-actions">
        <button type="button" className="pp-button" onClick={onClose}>
          Cancel
        </button>
        <button
          type="button"
          className="pp-button"
          disabled={Boolean(blocked) || stage.isSuccess}
          onClick={() => data && stage.mutate(data)}
        >
          Stage for Apply
        </button>
        <button
          type="button"
          className="pp-button pp-button-primary"
          aria-disabled={blocked ? true : undefined}
          aria-describedby={blocked ? reasonId : undefined}
          onClick={() => !blocked && data && accept.send(data, edits.savedIn(plan))}
        >
          Accept
        </button>
        {blocked && (
          <span id={reasonId} className="pp-mutation-reason">
            {blocked}
          </span>
        )}
      </div>
    </Dialog>
  );
}

const typing = () => document.activeElement?.matches(".pp-field input, .pp-quantity") ?? false;

type PinDraft = (id: number, onlyIfPinned?: boolean) => void;

function useInstalledPlan(queryData: PlanData) {
  const [installed, setInstalled] = useState<OpenPlan | null>(null);
  if (
    installed &&
    installed.draft.workspace.draft.draft_id === queryData.draft?.workspace.draft.draft_id
  ) {
    setInstalled(null);
    return [queryData, setInstalled] as const;
  }
  return [installed ?? queryData, setInstalled] as const;
}

/** The draft the Accept gate was opened for: as it is now or, once `replaced`, as it was last. */
function useGate(active: boolean, open: DraftWorkspace | undefined, restored: boolean) {
  const [workspace, setGate] = useState((restored && open) || null);
  const replaced = workspace !== null && workspace.draft.draft_id !== open?.draft.draft_id;
  if (workspace && !active) setGate(null);
  else if (workspace && !replaced && open && workspace !== open) setGate(open);
  return [workspace && { workspace, replaced }, setGate] as const;
}

function PlanBody({
  id,
  queryData,
  readError,
  pinDraft,
  active,
  stale,
  setStale,
  read,
}: {
  id: number;
  queryData: PlanData;
  readError: Error | null;
  pinDraft: PinDraft;
  active: boolean;
  stale: OpenPlan | null;
  setStale: (data: OpenPlan | null) => void;
  read: PlanRead;
}) {
  const client = useQueryClient();
  const sourceRef = useRef<OpenPlan | null>(null);
  const [current, setInstalled] = useInstalledPlan(queryData);
  const data = stale ?? current;
  const draft = data.draft;
  const draftId = draft?.workspace.draft.draft_id;
  const location = useLocation();
  const navigate = useNavigate();
  // History's Restore as draft lands here with the restored draft, whose gate opens at once.
  // The state is cleared so a reload or Back does not open it again.
  const [restored] = useState(() => {
    const state = restoredOf(location.state);
    return state && state.draftId === draftId ? state : null;
  });
  const [gate, setGate] = useGate(active, draft?.workspace, restored !== null);
  const edits = useUnsavedEdits(id);
  const markStale = (source: OpenPlan) => {
    sourceRef.current = source;
    pinDraft(source.draft.workspace.draft.draft_id);
    setStale(source);
    setGate(null);
  };
  const writes = useDraftWrites(id, edits, { pinDraft, recovery: sourceRef, markStale, read });
  const signingOut = useSyncExternalStore(onSignOutChange, isSigningOut);
  const locked = stale !== null || signingOut;
  // A draft that waits to be refreshed is read-only for that reason.
  const unsure = useIsUnsure(edits) && stale === null;
  const waits = useOverdue(unsure, UNREAD_NOTE_MS);
  useEffect(() => {
    if (active && restoredOf(location.state)) {
      void navigate(location.pathname, { replace: true, state: null });
    }
  }, [active, location.state, location.pathname, navigate]);
  const [accepted, setAccepted] = useState<AcceptDraftReceipt | null>(null);
  // A field's blur can start a save in the same turn as a click, so ask the cache, not
  // the last render, whether one is still running.
  const saving = () => client.isMutating({ mutationKey: draftWriteKey(id) }) > 0;
  const busy = useIsMutating({ mutationKey: draftWriteKey(id) }) > 0;
  // A new editor starts from what is saved. What was typed in the last one becomes a note.
  const [editor, setEditor] = useState(0);
  const newEditor = () => setEditor((last) => last + 1);
  const [refreshed, setRefreshed] = useState<number | null>(null);
  const refresh = usePlanRefresh(id, sourceRef, saving, KEEP_EDITS, async (plan) => {
    await client.cancelQueries({ queryKey: planKey(id), exact: true });
    newEditor();
    const successor = plan.draft.workspace.draft.draft_id;
    pinDraft(successor);
    client.setQueryData(planKey(id), plan);
    sourceRef.current = null;
    setInstalled(plan);
    setStale(null);
    setRefreshed(successor);
    writes.header.reset();
    writes.parts.reset();
  });
  return (
    <>
      <div className="pp-plan-status">
        <p>{draft ? DRAFT_OPEN : NO_DRAFT}</p>
        {signingOut && <p role="status">Signing out. Plan fields are read-only.</p>}
        {accepted && (
          <p role="status">
            Accepted. The Plan is now version <span className="num">{accepted.plan_version}</span>.
          </p>
        )}
        {stale ? (
          <div className="pp-row-actions">
            <PointOfUseHelp topic="draft-accept" />
          </div>
        ) : (
          <div className="pp-row-actions">
            {draft ? (
              <MutationButton
                primary
                onClick={() => !sourceRef.current && setGate(draft.workspace)}
              >
                Review and accept
              </MutationButton>
            ) : (
              <MutationButton
                onClick={() => !saving() && writes.header.mutate({ changes: {}, key: newKey() })}
              >
                Start a draft
              </MutationButton>
            )}
            <PointOfUseHelp topic="draft-accept" />
          </div>
        )}
      </div>
      {stale ? (
        <RefreshNotice
          refresh={refresh}
          saving={busy}
          signedOutNote={<RefreshSignedOut error={refresh.error} />}
        />
      ) : refreshed === draftId ? (
        <p role="status">Draft refreshed from current Sources.</p>
      ) : null}
      <UnsavedNotes edits={edits} plan={data} />
      <SaveStatus writes={writes} edits={edits} plan={data} waits={waits} />
      <HeaderForm
        key={`header-${editor}`}
        data={data}
        writes={writes}
        busy={busy}
        locked={locked}
        unsure={unsure}
        edits={edits}
      />
      {draft && (
        <PartsTable
          key={`parts-${editor}`}
          parts={draft.workspace.parts}
          data={data}
          writes={writes}
          locked={locked}
          unsure={unsure}
          edits={edits}
        />
      )}
      {active && gate && !busy && !stale && (
        <AcceptGate
          id={id}
          {...gate}
          edits={edits}
          plan={data}
          planError={readError}
          restoredFrom={
            restored?.draftId === gate.workspace.draft.draft_id ? restored.summary : null
          }
          onClose={() => setGate(null)}
          onAccepted={(receipt) => {
            // It may answer after Cancel, when the gate is open for another draft.
            setGate((open) => (open?.draft.draft_id === receipt.draft_id ? null : open));
            // Nothing typed before it goes to the next draft by itself, unless the user closed
            // the gate and is typing now.
            const keeps = typing();
            if (edits.all().size > 0 && !keeps) newEditor();
            // A field that keeps a refused edit keeps the word on it too.
            if (!keeps || !edits.hasFailures()) {
              writes.header.reset();
              writes.parts.reset();
            }
            setAccepted(receipt);
            setRefreshed(null);
            void rereadBuild(client, id);
          }}
        />
      )}
    </>
  );
}

function RefreshSignedOut({ error }: { error: Error | null }) {
  return error && signedOut(error) ? <SignedOutNote /> : null;
}

/** The Plan tab: the draft's header and Parts, saved as they change, and the Accept gate. */
export function BuildPlan({ id, active }: { id: number; active: boolean }) {
  const location = useLocation();
  const [view, setView] = useState({ key: "initial", visited: active });
  // Keep local edits and refresh receipts across tabs. History's explicit Restore starts a new view.
  const key = active && restoredOf(location.state) ? location.key : view.key;
  if (active && (!view.visited || key !== view.key)) setView({ key, visited: true });
  const edits = useUnsavedEdits(id);
  useLayoutEffect(() => {
    if (!active) return;
    edits.openTab(true);
    return () => edits.openTab(false);
  }, [edits, active]);
  if (!active && !view.visited) return null;
  return (
    <div hidden={!active}>
      <BuildPlanScreen key={key} id={id} active={active} />
    </div>
  );
}

function BuildPlanScreen({ id, active }: { id: number; active: boolean }) {
  const connection = useConnection();
  const selected = useRef<number | null>(null);
  const [stale, setStale] = useState<OpenPlan | null>(null);
  const pinDraft: PinDraft = (draftId, onlyIfPinned) => {
    if (!onlyIfPinned || selected.current !== null) selected.current = draftId;
  };
  const edits = useUnsavedEdits(id);
  const planRead = planQuery(id, selected);
  const read: PlanRead = {
    ...planRead,
    queryFn: async (context) => {
      const readFrom = edits.startRead();
      const plan = await planRead.queryFn(context);
      return context.signal.aborted ? plan : readFrom(plan);
    },
  };
  const unsure = useIsUnsure(edits);
  const query = useQuery({
    ...read,
    enabled: active && !stale,
    refetchInterval: unsure && UNSURE_POLL_MS,
  });
  // The old draft stays on screen while a refresh runs, so one that hangs must say so.
  const hangs = useOverdue(query.isFetching && query.data !== undefined, REFRESH_ANSWER_MS);
  if (query.error instanceof CoreError && query.error.status === 404 && !query.data) {
    return <NotFound />;
  }
  const state = queryScreenState(query, connection);
  return (
    <ScreenTemplate
      title="Plan"
      subnav={<BuildTabs id={id} />}
      state={
        hangs && state.kind === "ready"
          ? {
              kind: "error",
              message: `The core has not answered for ${REFRESH_ANSWER_MS / 1000} seconds.`,
              lastData: query.data,
              updatedAt: query.dataUpdatedAt,
              retry: () => void query.refetch(),
            }
          : state
      }
      renderData={(data) => (
        <PlanBody
          id={id}
          queryData={data}
          readError={query.error}
          pinDraft={pinDraft}
          active={active}
          stale={stale}
          setStale={setStale}
          read={read}
        />
      )}
      empty={{ message: "" }}
    />
  );
}
