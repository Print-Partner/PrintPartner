import { useSyncExternalStore } from "react";
import { Link } from "react-router";

let signIn: string | null = null;
const listeners = new Set<() => void>();
/** The sign-in link while the session has ended and the page stays open because the user typed on it. */
export const keptPage = {
  subscribe(listener: () => void) {
    listeners.add(listener);
    return () => void listeners.delete(listener);
  },
  get: () => signIn,
  set(next: string | null) {
    signIn = next;
    for (const listener of listeners) listener();
  },
};

/** The sign-in link of a kept page, or null. */
export const useKeptPage = () => useSyncExternalStore(keptPage.subscribe, keptPage.get);

/** Says so on a page that stayed open, and in its dialog, where the page behind is hidden. */
export function SignedOutBanner() {
  const link = useKeptPage();
  if (link === null) return null;
  return (
    <p role="alert" className="pp-banner" data-kind="error">
      You were signed out. Copy any text you have not saved before you{" "}
      <Link to={link}>sign in</Link>.
    </p>
  );
}
