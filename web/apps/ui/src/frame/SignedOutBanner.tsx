import { useSyncExternalStore } from "react";
import { Link } from "react-router";

interface KeptPage {
  /** The sign-in link. */
  signIn: string;
  /** What to say first. */
  note?: string;
}

let kept: KeptPage | null = null;
const listeners = new Set<() => void>();
/** Set while the session has ended and the page stays open, as when the user typed on it. */
export const keptPage = {
  subscribe(listener: () => void) {
    listeners.add(listener);
    return () => void listeners.delete(listener);
  },
  get: () => kept,
  set(next: KeptPage | null) {
    kept = next;
    for (const listener of listeners) listener();
  },
};

/** The kept page, or null. */
export const useKeptPage = () => useSyncExternalStore(keptPage.subscribe, keptPage.get);

/** Says so on a page that stayed open, and in its dialog, where the page behind is hidden. */
export function SignedOutBanner() {
  const page = useKeptPage();
  if (page === null) return null;
  return (
    <p role="alert" className="pp-banner" data-kind="error">
      {page.note && `${page.note} `}You were signed out. Copy any text you have not saved before you{" "}
      <Link to={page.signIn}>sign in</Link>.
    </p>
  );
}
