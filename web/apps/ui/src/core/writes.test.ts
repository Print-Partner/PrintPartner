import { describe, expect, it } from "vitest";
import { CoreError, RedirectedWrite } from "./client";
import { RequestContractError } from "./rust";
import { isAutoRetryableLostSend, isAutoRetryableResend, lostSend, resendable } from "./writes";

describe("write recovery vs automatic retry helpers", () => {
  const redirect307 = new RedirectedWrite("POST", "/api/v2/plans", 307);
  const redirect308 = new RedirectedWrite("PUT", "/api/v2/plans/2/drafts/header", 308);
  const networkLost = new TypeError("Failed to fetch");
  const core503 = new CoreError(503, "/api/v2/plans", "Service unavailable");
  const core409 = new CoreError(409, "/api/v2/plans", "Conflict");
  const invalidRequest = new RequestContractError("/api/v2/plans");

  it("keeps RedirectedWrite uncertain for UI recovery while blocking automatic retry", () => {
    expect(lostSend(redirect307)).toBe(true);
    expect(resendable(redirect307)).toBe(true);
    expect(isAutoRetryableLostSend(redirect307)).toBe(false);
    expect(isAutoRetryableLostSend(redirect308)).toBe(false);
    expect(isAutoRetryableResend(redirect307)).toBe(false);
    expect(isAutoRetryableResend(redirect308)).toBe(false);

    expect(isAutoRetryableLostSend(networkLost)).toBe(true);
    expect(isAutoRetryableLostSend(core503)).toBe(false);
    expect(isAutoRetryableLostSend(core409)).toBe(false);
    expect(isAutoRetryableLostSend(invalidRequest)).toBe(false);

    expect(isAutoRetryableResend(networkLost)).toBe(true);
    expect(isAutoRetryableResend(core503)).toBe(true);
    expect(isAutoRetryableResend(core409)).toBe(false);
    expect(isAutoRetryableResend(invalidRequest)).toBe(false);
  });
});
