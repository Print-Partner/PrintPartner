import type { ReactNode } from "react";
import { Navigate, type RouteObject } from "react-router";
import {
  ForgotPasswordScreen,
  LoginScreen,
  ResetPasswordScreen,
  SetupScreen,
} from "./auth/AuthScreens";
import { FORGOT_PASSWORD, RESET_PASSWORD, SETUP, SIGN_IN } from "./auth/next";
import { BoardScreen } from "./board/BoardScreen";
import { BuildCheckoff } from "./builds/BuildCheckoff";
import { BuildHistory } from "./builds/BuildHistory";
import { BuildMachine } from "./builds/BuildMachine";
import { BuildPlan } from "./builds/BuildPlan";
import { BuildProduction } from "./builds/BuildProduction";
import {
  BuildOverview,
  BUILD_TABS,
  BuildWorkspace,
  type BuildTabPath,
} from "./builds/BuildWorkspace";
import { BuildsList } from "./builds/BuildsList";
import { FarmLog } from "./farm/FarmLog";
import { FarmScreen } from "./farm/FarmScreen";
import { FirstRunPrompt } from "./first-run/FirstRunPrompt";
import { FirstRunScreen } from "./first-run/FirstRunScreen";
import { BuildSources } from "./library/BuildSources";
import { LibraryScreen } from "./library/LibraryScreen";
import { LibraryJobsProvider } from "./library/libraryJobs";
import { MatchReview } from "./farm/MatchReview";
import { DESTINATIONS } from "./frame/destinations";
import { Frame } from "./frame/Frame";
import { ApplyPanel } from "./proposals/ApplyPanel";
import { ScheduleScreen } from "./schedule/ScheduleScreen";
import { DestinationScreen, NotFound, StatesSpecimen } from "./screen/screens";
import { SettingsScreen } from "./settings/SettingsScreen";
import { PRINTER_DISPLAY_STATES, PrinterStatus } from "./status/PrinterStatus";
import { BedClearNotifier } from "./today/BedClearNotifier";
import { TodayScreen } from "./today/TodayScreen";
import { TypeSpecimen } from "./type/TypeSpecimen";

function PrinterStates() {
  return (
    <>
      <h1>Printer states</h1>
      <ul className="printer-states">
        {PRINTER_DISPLAY_STATES.map((state) => (
          <li key={state}>
            <PrinterStatus state={state} />
          </li>
        ))}
      </ul>
    </>
  );
}

/** Every Build tab's screen. A new tab without one is a type error, not a placeholder. */
const BUILD_TAB_SCREENS: Record<BuildTabPath, ReactNode> = {
  sources: <BuildSources />,
  plan: <></>, // BuildWorkspace keeps Plan mounted after the first visit.
  production: <BuildProduction />,
  checkoff: <BuildCheckoff />,
  machine: <BuildMachine />,
  history: <BuildHistory />,
};

export const routes: RouteObject[] = [
  // Outside the frame: nothing on these screens needs a session.
  { path: SIGN_IN, element: <LoginScreen /> },
  { path: SETUP, element: <SetupScreen /> },
  { path: FORGOT_PASSWORD, element: <ForgotPasswordScreen /> },
  { path: RESET_PASSWORD, element: <ResetPasswordScreen /> },
  {
    path: "/",
    element: (
      <LibraryJobsProvider>
        <BedClearNotifier />
        <Frame />
      </LibraryJobsProvider>
    ),
    children: [
      { index: true, element: <Navigate to="/today" replace /> },
      { path: "apply", element: <ApplyPanel /> },
      { path: "first-run", element: <FirstRunScreen /> },
      ...DESTINATIONS.map((d) => ({
        path: d.path.slice(1),
        element:
          d.path === "/builds" ? (
            <BuildsList />
          ) : d.path === "/today" ? (
            <TodayScreen firstRunPrompt={<FirstRunPrompt />} />
          ) : d.path === "/farm" ? (
            <FarmScreen />
          ) : d.path === "/schedule" ? (
            <ScheduleScreen />
          ) : d.path === "/library" ? (
            <LibraryScreen />
          ) : d.path === "/settings" ? (
            <SettingsScreen />
          ) : d.path === "/board" ? (
            <BoardScreen />
          ) : (
            <DestinationScreen destination={d} />
          ),
      })),
      {
        path: "builds/:id",
        element: (
          <BuildWorkspace plan={(id, active) => <BuildPlan key={id} id={id} active={active} />} />
        ),
        children: [
          { index: true, element: <BuildOverview /> },
          ...BUILD_TABS.flatMap((t) =>
            t.path === "" ? [] : [{ path: t.path, element: BUILD_TAB_SCREENS[t.path] }],
          ),
        ],
      },
      { path: "library/:sourceId", element: <LibraryScreen /> },
      { path: "farm/match", element: <MatchReview /> },
      { path: "farm/log", element: <FarmLog /> },
      { path: "states/printers", element: <PrinterStates /> },
      { path: "states/:kind", element: <StatesSpecimen /> },
      { path: "type", element: <TypeSpecimen /> },
      { path: "*", element: <NotFound /> },
    ],
  },
];
