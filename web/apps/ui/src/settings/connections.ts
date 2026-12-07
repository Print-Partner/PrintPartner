import type { RouteResponse } from "@print-partner/rust-client";
import { RedirectedRead } from "../core/client";
import { readCore } from "../core/rust";

export type Integration = RouteResponse<"listIntegrations">["integrations"][number];

/** `GET /api/v2/integrations`: every connection, without its secrets. */
export const integrationsQuery = {
  queryKey: ["core", "integrations"],
  queryFn: ({ signal }: { signal: AbortSignal }) =>
    readCore("listIntegrations", {}, signal, undefined, { rejectRedirect: true }),
  retry: (failures: number, error: Error) => !(error instanceof RedirectedRead) && failures < 3,
} as const;

export function needsCredentialReentry(integration: Integration): boolean {
  if (integration.kind === "prusalink") return !integration.has_password;
  if (integration.kind === "moonraker" || integration.kind === "spoolman") {
    return !integration.has_api_key;
  }
  return !integration.has_api_key && !integration.has_password;
}

export function missingIntegrationCredentialText(integration: Integration): string | null {
  if (!needsCredentialReentry(integration)) return null;
  if (integration.kind === "prusalink") {
    return "Password not saved — edit in Printers to re-enter if restored from a backup.";
  }
  if (integration.kind === "moonraker") {
    return "No API key saved — edit in Printers to re-enter if required after restore.";
  }
  if (integration.kind === "spoolman") {
    return "No API key saved — edit to re-enter if required after restore.";
  }
  return "Credentials not saved on this host — re-enter if restored from a backup.";
}

export function missingPrinterCredentialText(integration: Integration): string | null {
  if (integration.kind === "prusalink" && !integration.has_password) {
    return "Password not saved — edit to re-enter if restored from a backup.";
  }
  if (integration.kind === "moonraker" && !integration.has_api_key) {
    return "No API key saved — edit to re-enter if required after restore.";
  }
  return null;
}

/** A stored address as the screen may show it. `text` is null when it can't be shown. */
export interface ShownAddress {
  text: string | null;
  /** The stored address carried a user name, password, query or fragment, now left out. */
  hidden: boolean;
}

/**
 * The address to show for a stored `base_url`, or null when there is none. The core already
 * leaves out a user name, password, query and fragment; a row stored before that check, or a
 * core that answers one anyway, must still never put a password on screen. So this keeps only
 * the scheme, host, port and path, and shows text that is not a URL as nothing.
 */
export function shownAddress(stored: string | null): ShownAddress | null {
  if (stored === null) return null;
  let url: URL;
  try {
    url = new URL(stored);
  } catch {
    return { text: null, hidden: false };
  }
  if (url.username === "" && url.password === "" && url.search === "" && url.hash === "" && !stored.includes("@")) {
    return { text: stored, hidden: false };
  }
  return { text: `${url.protocol}//${url.host}${url.pathname}`, hidden: true };
}

export const HIDDEN_NOTE = "Sign-in details stored in this address are hidden.";
export const UNSHOWN_ADDRESS = "The stored address can't be shown.";
