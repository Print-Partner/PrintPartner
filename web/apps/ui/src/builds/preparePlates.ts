import { useMutation, useQueryClient, type UseQueryResult } from "@tanstack/react-query";
import { useState } from "react";
import { resendable } from "../core/writes";
import { plural } from "../screen/plate";
import {
  checkChoice,
  managedPlatesQuery,
  NothingSent,
  preparePlates,
  type ManagedPlateWorkspace,
  type SetupPlateWorkspace,
} from "./managedPlates";

type Request = { workspace: SetupPlateWorkspace; printerOf: ReadonlyMap<string, string> };

/**
 * The Prepare Plates form of one Build: whether it is open, its one write, and what became of
 * it. The write outlives the form, so closing the form does not hide its result. After any
 * answer but a success the Plates are read again, and nothing is sent a second time by itself.
 */
export function usePreparePlates(build: number, plates: UseQueryResult<ManagedPlateWorkspace>) {
  const client = useQueryClient();
  const { queryKey } = managedPlatesQuery(build);
  const [open, setOpen] = useState(false);
  const [notice, setNotice] = useState<{ revision: number; text: string } | null>(null);
  const kind = plates.data?.kind;
  if (open && kind !== undefined && kind !== "setup") setOpen(false);

  /** Reads the Plates again, and says so with `text` when the core has some now. */
  const reread = async (text: string) => {
    await client.invalidateQueries({ queryKey });
    const now = client.getQueryData<ManagedPlateWorkspace>(queryKey);
    if (now?.kind === "ready") setNotice({ revision: now.plate_revision_id, text });
  };
  const already = "This Plan already had Plates, so nothing was changed. These are its Plates.";

  const { mutate, reset, isPending, error } = useMutation({
    mutationFn: async ({ workspace, printerOf }: Request) => {
      await checkChoice(build, workspace);
      return preparePlates(build, workspace, printerOf);
    },
    retry: false,
    onSuccess: async (made, { printerOf }) => {
      await client.cancelQueries({ queryKey });
      client.setQueryData(queryKey, made);
      if (made.kind !== "ready") return;
      const [on, units] = [plural(made.plates.length, "Plate"), plural(printerOf.size, "unit")];
      setNotice({
        revision: made.plate_revision_id,
        text: `Prepared ${on} for ${units}. Nothing was sent to a printer.`,
      });
    },
    onError: (failure) =>
      reread(
        resendable(failure) && !(failure instanceof NothingSent)
          ? "The answer to Prepare Plates was lost, so these Plates were read from the core. Nothing was sent to a printer."
          : already,
      ),
  });

  return {
    open,
    notice,
    pending: isPending,
    error,
    readFailed: plates.isError,
    start: () => {
      reset();
      setOpen(true);
      // A unit printed since the tab opened does not make the core refuse the choice.
      void reread(already);
    },
    close: () => setOpen(false),
    clear: () => reset(),
    send: (workspace: SetupPlateWorkspace, printerOf: ReadonlyMap<string, string>) =>
      mutate({ workspace, printerOf }),
  };
}

export type PreparePlates = ReturnType<typeof usePreparePlates>;
