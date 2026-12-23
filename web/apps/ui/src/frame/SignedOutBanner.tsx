import { useSyncExternalStore } from "react";
import { Link } from "react-router";

let signIn: string | null = null;
const listeners = new Set<() => void>();
/** The sign-in link while the session has ended and the page stays open for its typed text. */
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

/** Says so on a page that stayed open, and in its dialog, where the page behind is hidden. */
export function SignedOutBanner() {
  const link = useSyncExternalStore(keptPage.subscribe, keptPage.get);
  if (link === null) return null;
  return (
    <p role="alert" className="pp-banner" data-kind="error">
      You were signed out, and the text you typed is not saved. Copy it before you{" "}
      <Link to={link}>sign in</Link>.
    </p>
  );
}
