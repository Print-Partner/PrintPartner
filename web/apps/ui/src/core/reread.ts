import type { QueryClient, QueryKey } from "@tanstack/react-query";
import { buildsQuery } from "./builds";
import { tasksQuery } from "./workflow";

/**
 * Reads `queryKey` again after a write. Invalidating alone joins a read still in flight that is the
 * first one, or that no screen shows any more, and that can answer with what the core held before
 * the write. A first read is ended and started again. Another one goes on, because a Plan edit
 * queued behind it waits for it and is for the draft it reads. What it answers counts as out of
 * date at once, so a screen that shows it reads again.
 */
export async function reread(client: QueryClient, queryKey: QueryKey) {
  await client.cancelQueries({ queryKey, predicate: ({ state }) => !state.data });
  const unseen = client.getQueryCache().findAll({
    queryKey,
    predicate: (query) => query.state.fetchStatus !== "idle" && !query.isActive(),
  });
  for (const query of unseen) {
    const again = () => client.invalidateQueries({ queryKey: query.queryKey, exact: true });
    query.promise?.then(again, again);
  }
  await client.invalidateQueries({ queryKey });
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
    ].map((queryKey) => reread(client, queryKey)),
  );
