import { skipToken, useQuery, useQueryClient, type QueryClient } from "@tanstack/react-query";
import { useLayoutEffect, useState, useSyncExternalStore } from "react";

/** Each Plan field's edits that are not saved, named for the user. */
export interface PendingEdits {
  set: (field: string, names: readonly string[]) => void;
  all: () => readonly string[];
  subscribe: (listener: () => void) => () => void;
}

function createPendingEdits(): PendingEdits {
  const fields = new Map<string, readonly string[]>();
  const listeners = new Set<() => void>();
  let all: readonly string[] = [];
  return {
    set: (field, names) => {
      if (names.length > 0) fields.set(field, names);
      else if (!fields.delete(field)) return;
      all = [...fields.values()].flat();
      listeners.forEach((listener) => listener());
    },
    all: () => all,
    subscribe: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

export function usePendingEdits(pending: PendingEdits, field: string, names: readonly string[]) {
  const text = JSON.stringify(names);
  useLayoutEffect(() => {
    pending.set(field, JSON.parse(text) as string[]);
    return () => pending.set(field, []);
  }, [pending, field, text]);
}

// Not under "core": nothing the core answers changes what the user typed.
const notesKey = (id: number) => ["plan-unsaved", id] as const;

/** Names edits whose field is gone, or is about to go. They stay until saved or dismissed. */
export function noteUnsaved(client: QueryClient, id: number, names: readonly string[]) {
  if (names.length === 0) return;
  // The user may be on another screen for longer than a cached read is kept.
  client.setQueryDefaults(notesKey(id), { gcTime: Infinity });
  client.setQueryData<string[]>(notesKey(id), (old = []) => [...new Set([...old, ...names])]);
}

/** Drops the notes for edits that are now saved, or all of them. */
export function forgetUnsaved(client: QueryClient, id: number, saved?: readonly string[]) {
  client.setQueryData<string[]>(notesKey(id), (old) =>
    old?.filter((name) => saved !== undefined && !saved.includes(name)),
  );
}

/** The fields' own unsaved edits, and the notes for edits that no field holds any more. */
export function useUnsavedEdits(id: number) {
  const client = useQueryClient();
  const [pending] = useState(createPendingEdits);
  const { data: notes = [] } = useQuery<string[]>({
    queryKey: notesKey(id),
    queryFn: skipToken,
    enabled: false,
    gcTime: Infinity,
  });
  // Leaving takes the fields away, and with them what was typed.
  useLayoutEffect(() => () => noteUnsaved(client, id, pending.all()), [client, id, pending]);
  return { pending, notes };
}

export function UnsavedNotes({
  notes,
  onDismiss,
}: {
  notes: readonly string[];
  onDismiss: () => void;
}) {
  if (!notes.length) return null;
  return (
    <section className="pp-plan-refresh" aria-label="Unsaved edits">
      <p>
        These edits were not saved, or the core did not confirm them. Compare them with the Plan
        below and enter again any you still need.
      </p>
      <ul>
        {notes.map((note) => (
          <li key={note}>{note}</li>
        ))}
      </ul>
      <button className="pp-button" type="button" onClick={onDismiss}>
        Dismiss unsaved edits
      </button>
    </section>
  );
}

/**
 * What Accept would leave out. The user goes on without exactly the edits named here, so the
 * choice ends when the list changes.
 */
export function useLeftOut(pending: PendingEdits, notes: readonly string[]) {
  const typed = useSyncExternalStore(pending.subscribe, pending.all);
  const names = [...new Set([...typed, ...notes])];
  const list = JSON.stringify(names);
  const [chosen, setChosen] = useState<string | null>(null);
  const without = chosen === list;
  return {
    waiting: names.length > 0 && !without,
    warning: names.length > 0 && (
      <div role="alert" className="pp-banner" data-kind="stale">
        <p>
          These edits were not saved, or the core did not confirm them. Accept uses only what is
          shown below this list.
        </p>
        <ul>
          {names.map((name) => (
            <li key={name}>{name}</li>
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
