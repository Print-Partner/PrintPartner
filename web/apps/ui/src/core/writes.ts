import { CoreError, RedirectedWrite, sentSignedOut, signedOut } from "./client";
import { RequestContractError } from "./rust";

/**
 * A new idempotency key. `crypto.randomUUID` exists only in secure contexts, and a shared
 * core may be opened over plain HTTP on the LAN, so random bytes build the key there.
 */
export const newKey = () =>
  typeof crypto.randomUUID === "function"
    ? crypto.randomUUID()
    : Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) =>
        b.toString(16).padStart(2, "0"),
      ).join("");

// A send that never reached the core, or whose answer was lost, is resent with the same key;
// the core answers a repeat with the first receipt and writes nothing. A refusal is not. A 401
// to a write that was sent counts as a lost answer (`signedOut`), but that page sends no more.
export const lostSend = (error: Error) =>
  !(error instanceof RequestContractError) &&
  (!(error instanceof CoreError) || sentSignedOut(error));
export const resendable = (error: Error) =>
  lostSend(error) || (error instanceof CoreError && error.status >= 500);

// Automatic mutation retries must never resend a redirected write, even outside AppQueryClient;
// UI recovery still treats RedirectedWrite as an unconfirmed outcome via lostSend / resendable.
// Nor one from a session that ended.
export const isAutoRetryableLostSend = (error: Error) =>
  !(error instanceof RedirectedWrite) && !signedOut(error) && lostSend(error);
export const isAutoRetryableResend = (error: Error) =>
  !(error instanceof RedirectedWrite) && !signedOut(error) && resendable(error);
/** Whether to offer the same write again: not on a page whose session ended, which sends nothing. */
export const offersResend = (error: Error) => !signedOut(error) && resendable(error);

export const reason = (error: Error) =>
  (error instanceof CoreError && error.detail) || error.message;
