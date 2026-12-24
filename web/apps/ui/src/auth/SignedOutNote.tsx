import { Link, useLocation } from "react-router";
import { signInFor } from "./next";

/**
 * Shown where a write failed with 401. The page stays, so the unsaved edit stays on
 * screen; the link leaves for sign-in only when the owner chooses to.
 */
export function SignedOutNote() {
  const location = useLocation();
  return (
    <>
      You were signed out, and this change may not be saved. Copy it before you{" "}
      <Link to={signInFor(location)}>sign in</Link>.
    </>
  );
}
