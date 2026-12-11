import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef } from "react";
import { readCore } from "../core/rust";
import { bedClearStatusQuery, nativeDesktop } from "../frame/nativeDesktop";
import { bedsToClear } from "./beds";
import { checkoffQuery } from "../core/checkoff";

/**
 * Tells the desktop about each bed that starts waiting for a person, once the owner opted in
 * (GRE-2207). Beds already waiting when it starts are not announced. Only the result id and
 * the printer's name cross the bridge; the result's file name never does. Today shows every
 * bed either way, so a refused or missing notification service changes nothing here.
 */
export function BedClearNotifier() {
  const desktop = nativeDesktop();
  return desktop ? <Watch desktop={desktop} /> : null;
}

function Watch({ desktop }: { desktop: NonNullable<ReturnType<typeof nativeDesktop>> }) {
  const client = useQueryClient();
  const status = useQuery(bedClearStatusQuery(desktop));
  const on = status.data?.enabled === true && status.data.available;
  const results = useQuery({ ...checkoffQuery, enabled: on });
  // The printer list Today and Settings read; a failed or Farm-off read names no printer.
  const printers = useQuery({
    queryKey: ["core", "printers"],
    queryFn: ({ signal }) => readCore("listPrinters", {}, signal),
    enabled: on,
  }).data?.printers;
  const seen = useRef<Set<string> | null>(null);
  useEffect(() => {
    if (!on) {
      seen.current = null;
      return;
    }
    if (!results.data) return;
    const waiting = bedsToClear(results.data.results, String).map((bed) => bed.result);
    if (seen.current === null) {
      seen.current = new Set(waiting.map((result) => result.id));
      return;
    }
    for (const result of waiting) {
      if (seen.current.has(result.id)) continue;
      seen.current.add(result.id);
      const printer = printers?.find((p) => p.id === result.printer_id)?.name ?? "";
      desktop
        .notifyBedClear({ event: result.id, printer })
        .then((outcome) => {
          if (outcome === "unavailable") void client.invalidateQueries(bedClearStatusQuery(desktop));
        })
        .catch(() => undefined);
    }
  }, [on, results.data, printers, desktop, client]);
  return null;
}
