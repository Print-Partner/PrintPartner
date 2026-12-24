import type { QueryClient, QueryKey } from "@tanstack/react-query";

/**
 * Reads `queryKey` again after a write. Invalidating alone joins a first read still in flight,
 * which can answer with what the core held before the write, so such a read is cancelled first.
 */
export async function reread(client: QueryClient, queryKey: QueryKey) {
  await client.cancelQueries({ queryKey, predicate: ({ state }) => !state.data });
  await client.invalidateQueries({ queryKey });
}
