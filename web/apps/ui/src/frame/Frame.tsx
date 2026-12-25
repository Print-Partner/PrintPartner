import { useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { NavLink, Outlet, useLocation, useNavigate } from "react-router";
import { SIGN_IN } from "../auth/next";
import { endSession, SENDS_NOTHING, signOutInDoubt } from "../core/client";
import { writeCore } from "../core/rust";
import { PrinterStreamProvider } from "../farm/printerStream";
import { PulseLine } from "../farm/PulseLine";
import { CommandPalette, type Command } from "./CommandPalette";
import { ConnectionProvider, useConnection } from "./connection";
import { DESTINATIONS, shortcutLabel } from "./destinations";
import { Dialog } from "./Dialog";
import { HelpDialog } from "./HelpDialog";
import { SignedOutBanner, useKeptPage } from "./SignedOutBanner";
import { useUnsavedWork } from "./unsavedWork";
import { useNativeMenu } from "./useNativeMenu";
import { SingleKeys, useCharacterShortcuts, useShortcuts } from "./useShortcuts";

function ConnectionLine() {
  const status = useConnection();
  const label = { checking: "Checking core", online: "Core reachable", offline: "Offline" }[status];
  return (
    <p role="status" className="pp-connection" data-status={status}>
      {label}
    </p>
  );
}

/**
 * Ends the session and opens the sign-in screen in place of this page, so Back does not
 * return to it. Cached reads are then dropped, so no earlier page shows signed-in
 * content; the sign-in screen's own status read stays. A failed sign-out says so and
 * stays here, since the session may still be valid. If it may have ended, this page sends no
 * more writes (`endSession`). The page goes with any edit that is not saved, so those are named
 * first.
 */
function SignOutButton() {
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const [asking, setAsking] = useState(false);
  const signedOut = useKeptPage() !== null;
  const unsaved = useUnsavedWork();
  const signOut = () => {
    setAsking(false);
    setBusy(true);
    setFailed(false);
    endSession(() => writeCore("signOut", {}))
      .then(async () => {
        await navigate(SIGN_IN, { replace: true, state: { signedOut: true } });
        queryClient.removeQueries({ predicate: (query) => query.queryKey[0] !== "auth" });
      })
      .catch(() => {
        setFailed(true);
        setBusy(false);
      });
  };
  if (signedOut) return null;
  return (
    <>
      <button
        type="button"
        className="pp-header-button"
        aria-disabled={busy || undefined}
        onClick={() => {
          if (busy) return;
          if (unsaved.isAny()) setAsking(true);
          else signOut();
        }}
      >
        Sign out
      </button>
      {failed && (
        <p role="alert" className="pp-auth-problem">
          Sign-out did not finish. Try again.{signOutInDoubt() && ` ${SENDS_NOTHING}`}
        </p>
      )}
      {asking && (
        <Dialog title="Sign out?" onClose={() => setAsking(false)}>
          {unsaved.list(<p role="status">Every edit is saved now.</p>)}
          <div className="pp-dialog-actions">
            <button type="button" className="pp-button" onClick={() => setAsking(false)}>
              Cancel
            </button>
            <button type="button" className="pp-button pp-button-primary" onClick={signOut}>
              Sign out anyway
            </button>
          </div>
        </Dialog>
      )}
    </>
  );
}

type Overlay = "palette" | "help" | null;

function FrameBody() {
  const navigate = useNavigate();
  const { pathname } = useLocation();
  const here = DESTINATIONS.find((d) => pathname === d.path || pathname.startsWith(`${d.path}/`));
  const [overlay, setOverlay] = useState<Overlay>(null);
  const [characterKeys, setCharacterKeys] = useCharacterShortcuts();
  const close = () => setOverlay(null);

  useShortcuts({
    characterKeys,
    dialogOpen: overlay !== null,
    togglePalette: () => setOverlay((o) => (o === "palette" ? null : "palette")),
    openHelp: () => setOverlay("help"),
    go: (path) => void navigate(path),
  });

  const commands: Command[] = [
    ...DESTINATIONS.map((d) => ({
      id: d.path.slice(1),
      label: `Go to ${d.label}`,
      shortcut: shortcutLabel(d),
      run: () => void navigate(d.path),
    })),
    {
      id: "first-run",
      label: "Open first-run setup",
      run: () => void navigate("/first-run"),
    },
    {
      id: "shortcuts",
      label: "Show keyboard shortcuts and help",
      shortcut: "?",
      run: () => setOverlay("help"),
    },
    {
      id: "character-keys",
      label: characterKeys ? "Turn off single-key shortcuts" : "Turn on single-key shortcuts",
      run: () => setCharacterKeys(!characterKeys),
    },
  ];
  useNativeMenu(here?.label ?? "Print Partner", commands, here?.path.slice(1));

  return (
    <div className="pp-frame">
      <a className="pp-skip" href="#main">
        Skip to content
      </a>
      <header className="pp-header">
        <span className="pp-name">Print Partner</span>
        <PulseLine />
        <ConnectionLine />
        <NavLink to="/apply" className="pp-header-button">
          Apply
        </NavLink>
        <button
          type="button"
          className="pp-header-button"
          aria-haspopup="dialog"
          onClick={() => setOverlay("palette")}
        >
          Commands <kbd className="pp-kbd">Cmd/Ctrl K</kbd>
        </button>
        <button
          type="button"
          className="pp-header-button"
          aria-haspopup="dialog"
          onClick={() => setOverlay("help")}
        >
          Help
        </button>
        <SignOutButton />
      </header>
      <nav aria-label="Main" className="pp-rail">
        <ul>
          {DESTINATIONS.map((d) => (
            <li key={d.path}>
              <NavLink to={d.path} className="pp-rail-link">
                <span>{d.label}</span>
                {characterKeys && (
                  <kbd className="pp-kbd" aria-hidden="true">
                    {shortcutLabel(d)}
                  </kbd>
                )}
              </NavLink>
            </li>
          ))}
        </ul>
      </nav>
      <main id="main" tabIndex={-1} className="pp-main">
        <SignedOutBanner />
        <SingleKeys value={characterKeys}>
          <Outlet />
        </SingleKeys>
      </main>
      {overlay === "palette" && <CommandPalette commands={commands} onClose={close} />}
      {overlay === "help" && (
        <HelpDialog
          onClose={close}
          characterKeys={characterKeys}
          setCharacterKeys={setCharacterKeys}
        />
      )}
    </div>
  );
}

/** The app frame: header with the pulse line, the rail, and the current screen. */
export function Frame() {
  return (
    <ConnectionProvider>
      <PrinterStreamProvider>
        <FrameBody />
      </PrinterStreamProvider>
    </ConnectionProvider>
  );
}
