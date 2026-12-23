import type { SendQueue } from "@print-partner/rust-client";
import { RedirectedRead } from "./client";
import { readCore } from "./rust";

export type QueuedSend = SendQueue["items"][number];

/** While a listed send is Sending, read the queue again this often. */
export const SENDING_POLL_MS = 3_000;

export const sendQueueQuery = {
  queryKey: ["core", "send-queue"],
  queryFn: ({ signal }: { signal: AbortSignal }) =>
    readCore("readSendQueue", {}, signal, undefined, { rejectRedirect: true }),
  // Kept while no screen shows it: its version is what tells that a held Undo step is spent.
  gcTime: Infinity,
  retry: (failures: number, error: Error) => !(error instanceof RedirectedRead) && failures < 3,
} as const;

type SendStatus = "Not sent" | "Sending" | "Sent" | "Failed" | "Outcome unknown";

export function sendStatus(item: QueuedSend): SendStatus {
  if (item.outcome_unknown) return "Outcome unknown";
  switch (item.state) {
    case "queued":
      return "Not sent";
    case "sending":
      return "Sending";
    case "done":
      return "Sent";
    default:
      return "Failed";
  }
}
