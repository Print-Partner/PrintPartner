/** Loads `address` afresh, so nothing this page still holds or waits to send outlives it. */
export const leaveTo = (address: string) => window.location.replace(address);
