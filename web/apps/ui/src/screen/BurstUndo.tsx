import { useMutation, type UseMutationResult } from "@tanstack/react-query";
import { useEffect, useRef, type RefObject } from "react";
import { CoreError, RedirectedWrite } from "../core/client";
import { isAutoRetryableLostSend, lostSend } from "../core/writes";

// A resent undo whose first answer was lost finds the burst already undone.
const ALREADY_UNDONE = "This Checkoff burst was already undone";

export const shouldRetryBurstUndo = (failures: number, error: Error) =>
  !(error instanceof RedirectedWrite) && failures < 2 && isAutoRetryableLostSend(error);

/**
 * Undo of a checkoff burst, one at a time: a second click before the first answer would
 * send it again. A lost send is retried, and "already undone" after a lost send means the
 * undo landed, so it counts as done (`null`); so does any refusal `landed` says only a
 * landed undo gets. `reload` runs once the undo settles and the next undo waits for it; focus
 * moves to the outcome, because the Undo button goes away with the undo. `begin` runs as an
 * undo starts, and what it answers runs if that undo landed.
 */
export function useBurstUndo<E extends { id: string }, R>(
  send: (entry: E) => Promise<R>,
  reload: () => Promise<unknown>,
  landed: (error: CoreError, entry: E) => boolean = () => false,
  begin: (entry: E) => (() => void) | undefined = () => undefined,
) {
  const inFlight = useRef(false);
  // Entries whose undo send was lost: a later "already undone" means it landed.
  const lostUndos = useRef(new Set<string>());
  const message = useRef<HTMLDivElement>(null);
  const undo = useMutation({
    mutationFn: async (entry: E) => {
      try {
        return await send(entry);
      } catch (error) {
        if (error instanceof Error && lostSend(error)) lostUndos.current.add(entry.id);
        const done =
          error instanceof CoreError &&
          lostUndos.current.has(entry.id) &&
          (error.detail === ALREADY_UNDONE || landed(error, entry));
        if (!done) throw error;
        return null;
      }
    },
    retry: shouldRetryBurstUndo,
    onMutate: begin,
    onSuccess: (_answer, _entry, onLanded) => onLanded?.(),
    // The next undo waits for the reload, because until then the table still offers Undo
    // on the entry just undone.
    onSettled: async () => {
      try {
        await reload();
      } finally {
        inFlight.current = false;
      }
    },
  });
  useEffect(() => {
    if (undo.isSuccess || undo.isError) message.current?.focus();
  }, [undo.isSuccess, undo.isError, undo.submittedAt]);
  const start = (entry: E) => {
    if (inFlight.current) return;
    inFlight.current = true;
    undo.mutate(entry);
  };
  return { undo, start, message };
}

/** What happened to the last undo: done, refused, or maybe lost on the way. */
export function UndoOutcome<E, R>({
  undo,
  message,
  what,
  done,
  reloaded,
}: {
  undo: UseMutationResult<R | null, Error, E>;
  message: RefObject<HTMLDivElement | null>;
  /** The undone record, such as "checkoff burst". */
  what: string | undefined;
  done: string;
  /** What was reloaded to show the outcome, such as "The log". */
  reloaded: string;
}) {
  return (
    <div ref={message} tabIndex={-1}>
      {undo.isError &&
        (lostSend(undo.error) ? (
          <div role="alert" className="pp-banner" data-kind="stale">
            <p>
              The undo of the {what} may not have reached the core. {reloaded} was reloaded and
              shows what happened.
            </p>
            <p className="pp-banner-detail">{undo.error.message}</p>
          </div>
        ) : (
          <div role="alert" className="pp-banner" data-kind="error">
            <p>Could not undo the {what}.</p>
            <p className="pp-banner-detail">{undo.error.message}</p>
          </div>
        ))}
      {undo.isSuccess && <p role="status">{done}</p>}
    </div>
  );
}
