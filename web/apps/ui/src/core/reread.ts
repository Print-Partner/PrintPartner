import type { Query, QueryClient } from "@tanstack/react-query";
import { buildsQuery } from "./builds";
import { tasksQuery } from "./workflow";

/** The `meta` of a query whose answer no write changes, as it does not show what the core holds. */
export const ASKS = { asks: true };

/** First reads that `rereadOpen` started again and that still run. */
const restarted = new WeakSet<Query>();

/**
 * Reads again what is being read while a write gets its answer: that read can tell what the core
 * held before the write. Invalidating is not enough, because it joins a screen's first read.
 *
 * A first read is ended and started again, once: many writes in a row must not keep a screen
 * loading. Another one goes on, because a Plan edit queued behind it waits for it and is for the
 * draft it reads, and it is read again after that.
 */
export function rereadOpen(client: QueryClient) {
  const open = client.getQueryCache().findAll({
    predicate: (query) => query.state.fetchStatus !== "idle" && !query.meta?.asks,
  });
  for (const query of open) {
    const again = () => client.invalidateQueries({ queryKey: query.queryKey, exact: true });
    if (query.state.data === undefined && query.isActive() && !restarted.has(query)) {
      restarted.add(query);
      // Whoever waits for the ended read gets the answer of the new one.
      void query.cancel({ silent: true });
      void again().finally(() => restarted.delete(query));
      continue;
    }
    // When it is not idle, a newer read has taken its place.
    const after = () => (query.state.fetchStatus === "idle" ? again() : undefined);
    query.promise?.then(after, after);
  }
}

/**
 * Reads again what a write to one Build's Plan changes, on its own screens and in the lists. Call
 * it once the write is answered, or once a read has told of another window's write. A refresh
 * that is under way goes on and is read again after, because a Plan edit can wait for it.
 */
export function rereadBuild(client: QueryClient, id: number) {
  rereadOpen(client);
  return Promise.all(
    [
      ["core", "plan", id],
      ["core", "build", id],
      ["core", "workflow", id],
      ["core", "history", id],
      buildsQuery.queryKey,
      tasksQuery.queryKey,
    ].map((queryKey) => client.invalidateQueries({ queryKey }, { cancelRefetch: false })),
  );
}
