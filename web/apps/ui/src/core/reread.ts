import type { QueryClient } from "@tanstack/react-query";
import { buildsQuery } from "./builds";
import { tasksQuery } from "./workflow";

/** The `meta` of a query whose answer no write changes, as it does not show what the core holds. */
export const ASKS = { asks: true };

/**
 * Reads again what is being read while a write gets its answer: that read can tell what the core
 * held before the write. Invalidating is not enough, because it joins a screen's first read.
 *
 * A first read is ended and started again. Another one goes on, because a Plan edit queued behind
 * it waits for it and is for the draft it reads, and it is read again after that.
 */
export function rereadOpen(client: QueryClient) {
  const open = client.getQueryCache().findAll({
    predicate: (query) => query.state.fetchStatus !== "idle" && !query.meta?.asks,
  });
  for (const query of open) {
    const again = () => client.invalidateQueries({ queryKey: query.queryKey, exact: true });
    if (query.state.data === undefined && query.isActive()) {
      // Whoever waits for the ended read gets the answer of the new one.
      void query.cancel({ silent: true });
      void again();
      continue;
    }
    // When it is not idle, a newer read has taken its place.
    const after = () => (query.state.fetchStatus === "idle" ? again() : undefined);
    query.promise?.then(after, after);
  }
}

/** Reads again what a write to one Build's Plan changes, on its own screens and in the lists. */
export const rereadBuild = (client: QueryClient, id: number) =>
  Promise.all(
    [
      ["core", "plan", id],
      ["core", "build", id],
      ["core", "workflow", id],
      ["core", "history", id],
      buildsQuery.queryKey,
      tasksQuery.queryKey,
    ].map((queryKey) => client.invalidateQueries({ queryKey })),
  );
