import { readCore } from "./rust";

/** `GET /api/v2/schedule`: each printer's plates, with the print time and grams recorded for each. */
export const scheduleQuery = {
  queryKey: ["core", "schedule"],
  queryFn: ({ signal }: { signal: AbortSignal }) => readCore("readSchedule", {}, signal),
} as const;
