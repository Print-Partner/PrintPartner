/**
 * Pairing and signed-in devices (T-18, docs/pairing-and-devices.md) through the generated
 * Rust client. Settings lists and revokes devices and issues codes; sign-in redeems a code.
 */
import type { RouteResponse } from "@print-partner/rust-client";
import { queryOptions } from "@tanstack/react-query";
import { readCore, writeCore } from "./rust";

export type PairingCode = RouteResponse<"createPairingCode">;
export type Device = RouteResponse<"listDevices">["devices"][number];

/** GET /settings/devices: every session of this account, the caller's marked `current`. */
export const devicesQuery = queryOptions({
  queryKey: ["core", "devices"],
  queryFn: ({ signal }) => readCore("listDevices", {}, signal),
});

/** POST /auth/pairing-codes: a new six-digit code; it replaces any unredeemed one. */
export const createPairingCode = () => writeCore("createPairingCode", {});

/** DELETE /settings/devices/{id}: ends that session at once. */
export const revokeDevice = (id: string) => writeCore("revokeDevice", { id });

/**
 * POST /auth/pairing-codes/redeem. On success the core sets this browser's session cookie.
 * A 401 is an unknown, used or expired code; a 429 is the attempt limit.
 */
export const redeemPairingCode = (code: string, deviceName: string) =>
  writeCore("redeemPairingCode", {}, {
    code,
    ...(deviceName ? { device_name: deviceName } : {}),
  });

/** A six-digit code, or null for anything else. */
export function pairingCode(text: string | null | undefined): string | null {
  const code = text?.replace(/\s/g, "") ?? "";
  return /^\d{6}$/.test(code) ? code : null;
}
