import { vi } from "vitest";
import type { BedClearOutcome, BedClearStatus, NativeDesktop } from "./nativeDesktop";

/** A fake desktop bridge installed on `window`, as pp-desktop's init script would. */
export function installDesktop(
  status: BedClearStatus = { enabled: false, available: true },
  outcome: BedClearOutcome = "shown",
) {
  const desktop = {
    syncMenu: vi.fn<NativeDesktop["syncMenu"]>(() => Promise.resolve()),
    notifyBedClear: vi.fn<NativeDesktop["notifyBedClear"]>(() => Promise.resolve(outcome)),
    bedClearNotifications: vi.fn<NativeDesktop["bedClearNotifications"]>(() =>
      Promise.resolve(status),
    ),
    setBedClearNotifications: vi.fn<NativeDesktop["setBedClearNotifications"]>((enabled) =>
      Promise.resolve({ enabled, available: true }),
    ),
  };
  window.__PRINT_PARTNER_NATIVE_DESKTOP__ = desktop;
  return desktop;
}
