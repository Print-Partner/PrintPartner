import type { ProfileList } from "@print-partner/rust-client";
import { hashKey, useQueryClient, type QueryClient } from "@tanstack/react-query";
import { useId, useLayoutEffect, useState, useSyncExternalStore, type ReactNode } from "react";
import { buildsQuery } from "../core/builds";
import type { UnsavedWork } from "../frame/unsavedWork";
import { identityOf, type PlanData } from "./plan";

/** One value typed in one field. */
interface TypedValue {
  /** The field and the value, as the user is told of them. */
  name: string;
  /** The value as a save sends it. */
  value: FieldValue;
  /** What the field held as far as the user has seen, which can be older than the Plan here. */
  was: Taken;
  /** What the same field holds in `plan`, or undefined when it has no such field. */
  read: (plan: PlanData) => FieldValue | undefined;
  /** What the core checks a save of it against: `partsVersion` or `headerVersion`. */
  version: (plan: PlanData) => string;
}

type FieldValue = string | number | boolean | null;

/** A saved value that a field took from the Plan, and when (`now`). */
export interface Taken<T extends FieldValue | undefined = FieldValue | undefined> {
  value: T;
  at: number;
}

const isSavedIn = ({ read, value }: TypedValue, plan: PlanData) => read(plan) === value;

const draftIdOf = ({ draft }: PlanData) => draft?.workspace.draft.draft_id ?? null;
const baseOf = ({ base }: Pick<PlanData, "base">) =>
  JSON.stringify([base.revision_id, base.plan_version]);
const seenIn = ({ was }: TypedValue, plan: PlanData, seenAt: number) => ({
  was,
  seenAt,
  seenDraftId: draftIdOf(plan),
  draftId: draftIdOf(plan),
  base: baseOf(plan),
});

/**
 * What a Part save is checked against. The core refuses a save made for another version, so one
 * that lands does so in the version it was sent for.
 */
export const partsVersion = ({ draft }: PlanData) =>
  JSON.stringify(draft && identityOf(draft.workspace.draft));
/** What a header save is checked against. A Part save lands whatever became of the header. */
export const headerVersion = (plan: PlanData) =>
  JSON.stringify([partsVersion(plan), plan.draft?.header?.header_version]);

/** A value, and what the user saw when they began to type it. */
interface SeenValue extends TypedValue {
  /** When they began. */
  seenAt: number;
  seenDraftId: number | null;
  /** The draft it is for. Null for the next one, when none was open or that one was accepted. */
  draftId: number | null;
  /** The accepted Plan it is for, when `draftId` is null. */
  base: string;
}

/** The last value typed in one field. */
interface Edit extends SeenValue {
  /** When it was typed or sent. An answer to an older save of the same field says nothing of it. */
  at: number;
  /** When it came into this state. Only a read that began after that can tell whether it is saved. */
  stateAt: number;
  state: "typed" | "sent" | "failed";
  /** No answer said that the core refused it, so it may be saved after all. */
  isUnsure?: boolean;
  /** The component it was typed in. */
  owner: string;
}

/** One save, and the fields it carries. */
export interface SentEdits {
  at: number;
  owner: string;
  values: Readonly<Record<string, SeenValue>>;
}

/** One value sent for a field, which the Plan can hold because of this page. */
interface SentValue extends TypedValue {
  at: number;
  /** The version its save can land in. A read that began after `since` is of that or a later one. */
  went?: { since: number; version: string };
  /** When its save had an outcome. A read that began after that shows what became of it. */
  settledAt?: number;
}

/** Why the saves that waited are not sent: the last save failed, or no read has answered since. */
export interface Stopped {
  reason?: Error;
}

/** Edits by field, each as it was at one moment. */
export type SomeEdits = readonly (readonly [string, Edit])[];

/**
 * The edits of one Build's Plan that the core has not saved, one for each field. It outlives the
 * Plan tab, so an edit stays named when its field goes and when its save fails after that.
 */
function createUnsavedEdits() {
  let edits: ReadonlyMap<string, Edit> = new Map();
  let clock = 0;
  const onScreen = new Set<string>();
  /** The Plan tab keeps its fields while another tab of the Build is open. */
  let isTabOpen = false;
  let buildName: string | null = null;
  /** When each save that failed was sent. */
  const failures = new Set<number>();
  /** By field, the values that the Plan can hold because this page sent them. */
  const sentValues = new Map<string, SentValue[]>();
  /**
   * By field, the last value of this page that the core saved, and when it said so. Undefined once
   * a read has shown that another window replaced it, so nothing on screen is saved.
   */
  const confirmed = new Map<string, Taken & Pick<TypedValue, "read">>();
  /** When a save last had an outcome. The Plan held here can come from its answer. */
  let lastOutcomeAt = 0;
  /** The draft that the last header save left, which can be one it started, and when. */
  let lastDraft: { id: number; at: number } | null = null;
  /** The last save that failed. Those sent before that do not go out after it. */
  let stopped: (Stopped & { at: number }) | null = null;
  /** Since when it is not known what the Plan holds. Only a read that began after that can tell. */
  let unsureSince: number | null = null;
  /** The Plan as the core last answered with it, and when that read began. */
  let lastRead: { plan: PlanData; at: number } | null = null;
  const isSameDraft = (from: number | null, to: number | null) =>
    from === to || (from === null && to !== null && to === lastDraft?.id);
  /**
   * Whether `plan` still is the Plan that the value is for. With no draft open that is the accepted
   * one, or the draft this page started from it. Once that draft is gone, it is neither.
   */
  const isFor = ({ draftId, base, seenAt }: SeenValue, plan: PlanData) => {
    const open = draftIdOf(plan);
    if (draftId !== null || open !== null) return isSameDraft(draftId, open);
    return base === baseOf(plan) && (lastDraft?.at ?? 0) < seenAt;
  };
  const listeners = new Set<() => void>();
  const change = (alter: (next: Map<string, Edit>) => void) => {
    const next = new Map(edits);
    alter(next);
    edits = next;
    listeners.forEach((listener) => listener());
  };
  /** Whether no field on screen holds the edit, nor a save that may yet go through. */
  const isNote = ({ owner, state }: Edit) => !onScreen.has(owner) && state !== "sent";
  /**
   * Whether another draft took the place of the one it was typed in, and holds the same value. A
   * read that began before it was typed tells nothing: the Plan can have changed since.
   */
  const isInNextDraft = (edit: Edit) =>
    lastRead !== null &&
    lastRead.at > edit.stateAt &&
    edit.state === "typed" &&
    !isSameDraft(edit.seenDraftId, draftIdOf(lastRead.plan)) &&
    isSavedIn(edit, lastRead.plan);
  /** What the user knows the field to hold: what it took, or what this page saved in it since. */
  const knownIn = (field: string, { was }: TypedValue) => {
    const own = confirmed.get(field);
    return own && own.at > was.at ? own.value : was.value;
  };
  /** What the Plan holds as far as this page knows, also what another window put there. */
  const latestIn = (field: string, edit: TypedValue) => {
    const own = confirmed.get(field);
    if (!lastRead || (own && own.at > lastRead.at)) return knownIn(field, edit);
    return edit.read(lastRead.plan);
  };
  /**
   * A value set back to what the Plan holds is no edit, unless a save that this page sent can have
   * put another there.
   */
  const isSetBack = (field: string, edit: Edit) =>
    edit.state === "typed" &&
    edit.value === latestIn(field, edit) &&
    (sentValues.get(field) ?? []).every(({ value }) => value === edit.value);
  const isNewer = (field: string, at: number) => (edits.get(field)?.at ?? 0) > at;
  const forgetSent = (field: string, isPast: (sent: SentValue) => boolean) =>
    void sentValues.set(
      field,
      (sentValues.get(field) ?? []).filter((sent) => !isPast(sent)),
    );
  const note = (field: string, at: number, what: Partial<SentValue>) =>
    void sentValues.set(
      field,
      (sentValues.get(field) ?? []).map((sent) => (sent.at === at ? { ...sent, ...what } : sent)),
    );
  const settle = (field: string, at: number) => note(field, at, { settledAt: lastOutcomeAt });
  const readFrom = (plan: PlanData, at: number) => {
    lastRead = { plan, at };
    if (unsureSince !== null && at > unsureSince) unsureSince = null;
    // The save has landed or never will: it has an outcome, or the version it was for is gone.
    const isPast = ({ went, settledAt, version }: SentValue) =>
      at > (settledAt ?? at) ||
      (went !== undefined && at > went.since && version(plan) !== went.version);
    // Another window has changed these since, so only it can bring the value back.
    for (const field of sentValues.keys()) {
      forgetSent(field, (sent) => isPast(sent) && !isSavedIn(sent, plan));
    }
    for (const [field, own] of confirmed) {
      const isReplaced = at > own.at && own.read(plan) !== own.value;
      if (isReplaced) confirmed.set(field, { ...own, value: undefined });
    }
    change((next) =>
      edits.forEach(
        (edit, field) =>
          (edit.state === "failed" || isNote(edit)) &&
          at > edit.stateAt &&
          isSavedIn(edit, plan) &&
          next.delete(field),
      ),
    );
  };
  return {
    all: () => edits,
    /** The moment, for `Taken`. */
    now: () => clock,
    isNote,
    /** Every edit, also one whose save has no answer yet. */
    unsaved: () => [...edits].filter(([field, edit]) => !isSetBack(field, edit)),
    /** Those that the user cannot see in a field. */
    offScreen: () =>
      [...edits].filter(
        ([field, edit]) => !(isTabOpen && onScreen.has(edit.owner)) && !isSetBack(field, edit),
      ),
    /** What the core last called the Build. */
    buildName: () => buildName,
    called: (name: string) => {
      if (name === buildName) return;
      buildName = name;
      change(() => {});
    },
    subscribe: (listener: () => void) => {
      listeners.add(listener);
      return () => void listeners.delete(listener);
    },
    type: (owner: string, field: string, value: TypedValue, plan: PlanData) => {
      const last = edits.get(field);
      // While that is so, or its save has no answer, the field shows the user's own text, so they
      // have not seen what changed under it since.
      const at = ++clock;
      const { was, seenAt, seenDraftId, draftId, base } =
        last && last.state !== "failed" && last.owner === owner ? last : seenIn(value, plan, at);
      change((next) =>
        next.set(field, {
          ...value,
          at,
          stateAt: at,
          state: "typed",
          owner,
          was,
          seenAt,
          seenDraftId,
          draftId,
          base,
        }),
      );
    },
    /** Whether the field holds something that is not known to be saved. */
    has: (field: string) => edits.has(field),
    /** Whether the user has typed in the field since its last save. */
    isTyped: (field: string) => edits.get(field)?.state === "typed",
    /**
     * The user left the field with its saved value in it, or the one a save on its way carries.
     * When the Plan could not be read, that is only what was saved before, so a read decides.
     */
    clear: (field: string, isPlanRead: boolean) => {
      const edit = edits.get(field);
      if (!edit) return;
      const pending = sentValues.get(field)?.findLast((sent) => sent.settledAt === undefined);
      if (pending && pending.value === edit.value) {
        // Retyping the same value needs no second save. The original answer still owns this edit.
        const { at } = pending;
        change((next) => next.set(field, { ...edit, at, stateAt: at, state: "sent" }));
        return;
      }
      // A read that began before the user typed can bring the same value and be out of date.
      const isKnown = edit.value === knownIn(field, edit) || (lastRead?.at ?? 0) > edit.stateAt;
      change((next) =>
        isPlanRead && isKnown
          ? next.delete(field)
          : next.set(field, { ...edit, stateAt: ++clock, state: "failed", isUnsure: true }),
      );
    },
    /** `plan` is on screen now. What was typed since the last try was meant for an earlier one. */
    send: (owner: string, plan: PlanData, typed: Record<string, TypedValue>): SentEdits => {
      const at = ++clock;
      const values: Record<string, SeenValue> = {};
      for (const [field, value] of Object.entries(typed)) {
        const last = edits.get(field);
        const seen = last?.state === "typed" ? last : seenIn(value, plan, at);
        const { was, seenAt, seenDraftId, draftId, base } = seen;
        values[field] = { ...value, was, seenAt, seenDraftId, draftId, base };
        const before = sentValues.get(field) ?? [];
        sentValues.set(field, [...before, { ...value, at }]);
      }
      change((next) =>
        Object.entries(values).forEach(([field, value]) =>
          next.set(field, { ...value, at, stateAt: at, state: "sent", owner }),
        ),
      );
      return { at, owner, values };
    },
    /**
     * The turn of a save has come. Says whether it may go to `plan`. It may not when another draft
     * took the place of the one it is for, or when someone else changed one of its fields.
     */
    start: ({ at, values }: SentEdits, plan: PlanData) => {
      const maySend = Object.entries(values).every(([field, value]) => {
        if (!isFor(value, plan)) return false;
        const now = value.read(plan);
        const isOurs = (sent: SentValue) => sent.at < at && sent.value === now;
        if (now === undefined) return false;
        return now === knownIn(field, value) || sentValues.get(field)?.some(isOurs);
      });
      if (!maySend) return false;
      for (const [field, { version }] of Object.entries(values)) {
        note(field, at, { went: { since: lastOutcomeAt, version: version(plan) } });
      }
      return true;
    },
    leftDraft: (id: number) => {
      if (lastDraft?.id !== id) lastDraft = { id, at: ++clock };
    },
    /** A save failed for this `reason`. */
    stop: (reason: Error) => void (stopped = { at: ++clock, reason }),
    /** Why a save whose turn has come must not go out, or null. */
    stoppedBy: ({ at }: SentEdits): Stopped | null => {
      if (stopped && at < stopped.at) return stopped;
      return unsureSince === null ? null : {};
    },
    /** Whether a read that began after the moment `at` has answered. */
    isReadSince: (at: number) => (lastRead?.at ?? 0) > at,
    /** The Plan could not be read after a save. */
    doubt: () => {
      unsureSince = ++clock;
      change(() => {});
    },
    isUnsure: () => unsureSince !== null,
    /** The user left the field while nothing could be saved, so that it is named and not sent. */
    leftUnsaved: (field: string) =>
      change((next) => {
        const edit = edits.get(field);
        if (edit?.state === "typed")
          next.set(field, { ...edit, stateAt: ++clock, state: "failed", isUnsure: false });
      }),
    saved: ({ at, values }: SentEdits) => {
      lastOutcomeAt = ++clock;
      for (const [field, { value, read }] of Object.entries(values)) {
        const isKept = sentValues.get(field)?.some((sent) => sent.at === at);
        confirmed.set(field, { value: isKept ? value : undefined, at: lastOutcomeAt, read });
        forgetSent(field, (sent) => sent.at < at);
        settle(field, at);
      }
      change((next) =>
        Object.keys(values).forEach((field) => !isNewer(field, at) && next.delete(field)),
      );
    },
    /** `mayBeSaved` when no answer says that the core refused it. */
    failed: ({ at, owner, values }: SentEdits, mayBeSaved: boolean) => {
      failures.add(at);
      const stateAt = ++clock;
      lastOutcomeAt = stateAt;
      for (const field of Object.keys(values)) {
        if (mayBeSaved) settle(field, at);
        else forgetSent(field, (sent) => sent.at === at);
      }
      change((next) =>
        Object.entries(values).forEach(
          ([field, value]) =>
            !isNewer(field, at) &&
            next.set(field, {
              ...value,
              at,
              stateAt,
              state: "failed",
              isUnsure: mayBeSaved,
              owner,
            }),
        ),
      );
    },
    /**
     * A read of the Plan begins. Call the result with the Plan that the core answered with: what
     * failed before the read but is in it was saved after all. Two reads can overlap, and the older
     * one can answer last, so it returns the Plan of the newest.
     */
    startRead: () => {
      const at = ++clock;
      return (plan: PlanData): PlanData => {
        if (lastRead && at < lastRead.at) return lastRead.plan;
        readFrom(plan, at);
        return plan;
      };
    },
    hasFailures: () => [...edits.values()].some(({ state }) => state === "failed"),
    /** Whether a field of this save still holds something, sent or typed since, that `plan` lacks. */
    isLeft: ({ values }: SentEdits, plan: PlanData) =>
      Object.keys(values).some((field) => {
        const edit = edits.get(field);
        return edit !== undefined && !isSavedIn(edit, plan);
      }),
    /** Known before the save settles, which waits until the Plan has been read again. */
    hasFailed: ({ at }: SentEdits) => failures.has(at),
    /** The edits that `plan` holds, which an Accept of it publishes. */
    savedIn: (plan: PlanData): SomeEdits => [...edits].filter(([, edit]) => isSavedIn(edit, plan)),
    /** `acceptedId` is now `base`. Lets go of these, except where the user has typed since. */
    published: (acceptedId: number, base: PlanData["base"], some: SomeEdits) =>
      change((next) => {
        some.forEach(([field, edit]) => next.get(field) === edit && next.delete(field));
        // The user pressed Accept, so what they are typing in that draft is for the next one.
        next.forEach((edit, field) => {
          if (edit.state === "typed" && edit.draftId === acceptedId) {
            next.set(field, { ...edit, seenAt: ++clock, draftId: null, base: baseOf({ base }) });
          }
        });
      }),
    openTab: (isOpen: boolean) => {
      isTabOpen = isOpen;
      change(() => {});
    },
    enter: (owner: string) => void onScreen.add(owner),
    leave: (owner: string) => {
      onScreen.delete(owner);
      // A Part's row goes when another draft comes. Of a value that the draft holds, nothing is
      // left to save. This tells the listeners either way, as what counts as a note changed.
      change((next) =>
        edits.forEach(
          (edit, field) => edit.owner === owner && isInNextDraft(edit) && next.delete(field),
        ),
      );
    },
    /** `shown` is what the user saw. An edit left out of that list must stay. */
    dismiss: (shown: SomeEdits) =>
      change((next) =>
        shown.forEach(([field, edit]) => next.get(field) === edit && next.delete(field)),
      ),
  };
}

export type UnsavedEdits = ReturnType<typeof createUnsavedEdits>;

type Plans = Map<number, UnsavedEdits>;
const byClient = new WeakMap<QueryClient, Plans>();

/**
 * Keeps the name that the core last gave each Build, as its edits can outlive every read of it. A
 * rename does not wait for the Plan to be read again.
 */
function learnNames(client: QueryClient, plans: Plans) {
  client.getQueryCache().subscribe((event) => {
    if (event.type !== "updated" || event.action.type !== "success") return;
    const { queryKey, state } = event.query;
    const [, kind, id] = queryKey;
    if (hashKey(queryKey) === hashKey(buildsQuery.queryKey)) {
      const { profiles } = state.data as ProfileList;
      for (const build of profiles) plans.get(build.id)?.called(build.name);
    } else if (queryKey.length === 3 && (kind === "build" || kind === "plan")) {
      const { build } = state.data as { build: { name: string } };
      plans.get(id as number)?.called(build.name);
    }
  });
}

function plansOf(client: QueryClient): Plans {
  const known = byClient.get(client);
  if (known) return known;
  const plans: Plans = new Map();
  byClient.set(client, plans);
  learnNames(client, plans);
  return plans;
}

/** Whether the Plan must be read before anything else can be saved (`doubt`). */
export const useIsUnsure = (edits: UnsavedEdits) =>
  useSyncExternalStore(edits.subscribe, edits.isUnsure);

export function useUnsavedEdits(id: number): UnsavedEdits {
  const plans = plansOf(useQueryClient());
  const edits = plans.get(id) ?? createUnsavedEdits();
  plans.set(id, edits);
  return edits;
}

/** Whether any Build has an edit that is not saved. */
export const hasUnsaved = (client: QueryClient) =>
  [...(byClient.get(client)?.values() ?? [])].some((edits) => edits.all().size > 0);

/** The edits, by Build, that no field on screen shows. It follows them, as a save can still land. */
export function OffScreenEdits({ client }: { client: QueryClient }) {
  return [...plansOf(client)].map(([id, edits]) => (
    <EditsOf key={id} id={id} edits={edits} which="offScreen" />
  ));
}

/** The number of edits that are not saved, of every Build. */
const countUnsaved = (client: QueryClient) =>
  [...plansOf(client).values()].reduce((count, edits) => count + edits.unsaved().length, 0);

/** What **Sign out** drops: every edit that is not saved, of every Build (`UnsavedWork`). */
export const unsavedPlanWork = (client: QueryClient): UnsavedWork => ({
  isAny: () => countUnsaved(client) > 0,
  list: (none) => <AllUnsaved client={client} none={none} />,
});

function AllUnsaved({ client, none }: { client: QueryClient; none: ReactNode }) {
  const plans = plansOf(client);
  const count = useSyncExternalStore(
    (listener) => {
      const stops = [...plans.values()].map((edits) => edits.subscribe(listener));
      return () => stops.forEach((stop) => stop());
    },
    () => countUnsaved(client),
  );
  if (count === 0) return none;
  return (
    <>
      {[...plans].map(([id, edits]) => (
        <EditsOf key={id} id={id} edits={edits} which="unsaved" />
      ))}
      <p>Signing out drops them.</p>
    </>
  );
}

function EditsOf({
  id,
  edits,
  which,
}: {
  id: number;
  edits: UnsavedEdits;
  which: "offScreen" | "unsaved";
}) {
  useSyncExternalStore(edits.subscribe, edits.all);
  const left = edits[which]();
  if (!left.length) return null;
  return (
    <>
      <p>
        These edits to the Plan of {edits.buildName() ?? `Build ${id}`} were not saved, or the core
        did not confirm them:
      </p>
      <ul className="pp-unsaved-edits">
        {left.map(([field, { name }]) => (
          <li key={field}>{name}</li>
        ))}
      </ul>
    </>
  );
}

/** Makes a component the owner of the edits typed in it, for as long as it is on screen. */
export function useOwner(edits: UnsavedEdits) {
  const owner = useId();
  useLayoutEffect(() => {
    edits.enter(owner);
    return () => edits.leave(owner);
  }, [edits, owner]);
  return owner;
}

/** Every edit that `plan` does not hold. */
const useMissing = (edits: UnsavedEdits, plan: PlanData) =>
  [...useSyncExternalStore(edits.subscribe, edits.all)].filter(
    ([, edit]) => !isSavedIn(edit, plan),
  );

/** What the fields on screen still hold of saves that failed. */
export const useFailedEdits = (edits: UnsavedEdits, plan: PlanData) =>
  useMissing(edits, plan)
    .filter(([, edit]) => edit.state === "failed" && !edits.isNote(edit))
    .map(([field, { name, isUnsure }]) => ({ field, name, isUnsure }));

/** The edits that no field on the Plan tab shows any more. */
export function UnsavedNotes({ edits, plan }: { edits: UnsavedEdits; plan: PlanData }) {
  const notes = useMissing(edits, plan).filter(([, edit]) => edits.isNote(edit));
  if (!notes.length) return null;
  // Only a draft shows its Parts, so without one a Part edit may be in the accepted Plan.
  const isUnknown = !plan.draft && notes.some(([, { read }]) => read(plan) === undefined);
  return (
    <section className="pp-plan-refresh" aria-label="Unsaved edits">
      <p>
        These edits were not saved, or the core did not confirm them.{" "}
        {isUnknown
          ? "No draft is open, so this page cannot tell whether the accepted Plan holds them. Start a draft to compare them with it."
          : "Compare them with the Plan below and enter again any you still need."}
      </p>
      <ul className="pp-unsaved-edits">
        {notes.map(([field, { name }]) => (
          <li key={field}>{name}</li>
        ))}
      </ul>
      <button className="pp-button" type="button" onClick={() => edits.dismiss(notes)}>
        Dismiss unsaved edits
      </button>
    </section>
  );
}

/**
 * What Accept would leave out. The user goes on without exactly the edits named here, so the
 * choice ends when the list changes.
 */
export function useLeftOut(edits: UnsavedEdits, plan: PlanData) {
  const unsaved = useMissing(edits, plan);
  const list = JSON.stringify(unsaved.map(([field, { name }]) => [field, name]));
  const [chosen, setChosen] = useState<string | null>(null);
  if (chosen !== null && chosen !== list) setChosen(null);
  const without = chosen === list;
  return {
    waiting: unsaved.length > 0 && !without,
    warning: unsaved.length > 0 && (
      <div role="alert" className="pp-banner" data-kind="stale">
        <p>
          These edits were not saved, or the core did not confirm them. Accept uses only what is
          shown below this list.
        </p>
        <ul className="pp-unsaved-edits">
          {unsaved.map(([field, { name }]) => (
            <li key={field}>{name}</li>
          ))}
        </ul>
        <label className="pp-setting">
          <input
            type="checkbox"
            checked={without}
            onChange={() => setChosen(without ? null : list)}
          />
          Go on without them
        </label>
      </div>
    ),
  };
}
