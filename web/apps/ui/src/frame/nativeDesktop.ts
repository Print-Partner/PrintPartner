/**
 * The desktop app's page bridge (GRE-2207). pp-desktop defines it on `window` for the core's
 * own origin only, so a browser, Docker or Connected page has none and every caller does
 * nothing there.
 */
interface NativeMenu {
  screen: string;
  commands: { id: string; label: string; current: boolean }[];
}

export type BedClearOutcome = "shown" | "off" | "duplicate" | "unavailable" | "refused";

/** `available` turns false once this computer's notification service refused or was missing. */
export interface BedClearStatus {
  enabled: boolean;
  available: boolean;
}

export interface NativeDesktop {
  syncMenu(menu: NativeMenu): Promise<void>;
  /** Only the result id and the printer's name: never a file, plate or part name. */
  notifyBedClear(event: { event: string; printer: string }): Promise<BedClearOutcome>;
  bedClearNotifications(): Promise<BedClearStatus>;
  setBedClearNotifications(enabled: boolean): Promise<BedClearStatus>;
}

declare global {
  interface Window {
    __PRINT_PARTNER_NATIVE_DESKTOP__?: NativeDesktop;
  }
}

/** The DOM event pp-desktop dispatches when a Commands menu item is chosen. */
export const NATIVE_COMMAND_EVENT = "print-partner:native-command";

export const nativeDesktop = (): NativeDesktop | null =>
  window.__PRINT_PARTNER_NATIVE_DESKTOP__ ?? null;

export const bedClearStatusQuery = (desktop: NativeDesktop) =>
  ({
    queryKey: ["desktop", "bed-clear-notifications"],
    queryFn: () => desktop.bedClearNotifications(),
    staleTime: Infinity,
    retry: false,
  }) as const;
