import { readCore } from "./rust";

/** Today rereads results and printer links this often, so a print that ends or a link that drops shows up. */
export const REFRESH_MS = 30_000;

/** Printer Checkoff results: Today, the bed-clear notifier, Farm and Job & Parts share this cache. */
export const checkoffQuery = {
  queryKey: ["core", "checkoff"],
  queryFn: ({ signal }: { signal: AbortSignal }) =>
    readCore("listPrinterCheckoff", {}, signal, undefined, { rejectRedirect: true }),
  refetchInterval: REFRESH_MS,
} as const;
