import { readCore } from "../core/rust";

/** Today rereads results and printer links this often, so a print that ends or a link that drops shows up. */
export const REFRESH_MS = 30_000;

/** The printer results Today lists; the bed-clear notifier shares this cache. */
export const checkoffQuery = {
  queryKey: ["core", "checkoff"],
  queryFn: ({ signal }: { signal: AbortSignal }) =>
    readCore("listPrinterCheckoff", {}, signal, undefined, { rejectRedirect: true }),
  refetchInterval: REFRESH_MS,
} as const;
