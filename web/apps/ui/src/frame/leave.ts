/**
 * Loads `address` afresh in place of the current entry, so nothing this page still holds or waits
 * to send outlives it. `location.replace` alone would only scroll when the page already has this
 * address and it names a section, such as `/settings#printers`.
 */
export function leaveTo(address: string): void {
  window.history.replaceState(null, "", address);
  window.location.reload();
}
