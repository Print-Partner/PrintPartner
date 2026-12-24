import { useSyncExternalStore } from "react";
import { Link } from "react-router";

interface KeptPage {
  /** The sign-in link. */
  signIn: string;
  /** What to say first. */
  note?: string;
}

/** A value for as long as this load of the app lasts. */
function pageStore<Value>() {
  let value: Value | null = null;
  const listeners = new Set<() => void>();
  return {
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => void listeners.delete(listener);
    },
    get: () => value,
    set(next: Value | null) {
      value = next;
      for (const listener of listeners) listener();
    },
  };
}

/** Set while the session has ended and the page stays open, as when the user typed on it. */
export const keptPage = pageStore<KeptPage>();
/** What the sign-in screens say first. Leaving them loads the app afresh, which ends it. */
export const signInNote = pageStore<string>();

/** The kept page, or null. */
export const useKeptPage = () => useSyncExternalStore(keptPage.subscribe, keptPage.get);
/** What to do after a request failed: `here`, or `later` on a kept page, which can do nothing. */
export const nextStep = (here: string, later: string) =>
  keptPage.get() ? `After you sign in, ${later}` : here;
export const useSignInNote = () => useSyncExternalStore(signInNote.subscribe, signInNote.get);

/** Says so on a page that stayed open, and in its dialog, where the page behind is hidden. */
export function SignedOutBanner() {
  const page = useKeptPage();
  if (page === null) return null;
  return (
    <p role="alert" className="pp-banner" data-kind="error">
      {page.note && `${page.note} `}You were signed out. Copy any text you have not saved before you{" "}
      <Link to={page.signIn}>sign in</Link>. What this page shows may be out of date, so after you
      sign in, check your last change before you repeat it.
    </p>
  );
}
