import type { QueryClient, QueryKey } from "@tanstack/react-query";

/**
 * Reads `queryKey` again after a write. Invalidating alone joins a read still in flight that is the
 * first one, or that no screen shows any more. It can answer with what the core held before the
 * write, so it is started again. Whoever waits for a refresh then waits for the new one: a Plan
 * edit queued behind another needs what that one saved.
 */
export async function reread(client: QueryClient, queryKey: QueryKey) {
  await client.cancelQueries({ queryKey, predicate: ({ state }) => !state.data });
  const unseen = client.getQueryCache().findAll({
    queryKey,
    predicate: (query) => query.state.fetchStatus !== "idle" && !query.isActive(),
  });
  for (const query of unseen) query.fetch(undefined, { cancelRefetch: true }).catch(() => {});
  await client.invalidateQueries({ queryKey });
}
