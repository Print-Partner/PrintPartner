import type { QueryClient, QueryKey } from "@tanstack/react-query";

/**
 * Reads `queryKey` again after a write. Invalidating alone joins a read still in flight that is the
 * first one, or that no screen waits for any more. It can answer with what the core held before the
 * write, so it is cancelled first.
 */
export async function reread(client: QueryClient, queryKey: QueryKey) {
  await client.cancelQueries({
    queryKey,
    predicate: (query) => !query.state.data || !query.isActive(),
  });
  await client.invalidateQueries({ queryKey });
}
