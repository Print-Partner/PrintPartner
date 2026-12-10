import type { Health } from "@print-partner/rust-client";
import { useQuery } from "@tanstack/react-query";
import { useId, type ReactNode } from "react";
import { healthQuery } from "../core/modules";
import { BackupsSection } from "./BackupsSection";
import { DesktopNotificationsSection } from "./DesktopNotificationsSection";
import { DevicesSection } from "./DevicesSection";
import { IntegrationsSection } from "./IntegrationsSection";
import { ModuleList } from "./ModulesSection";
import { PrintersSection } from "./PrintersSection";
import { useConnection } from "../frame/connection";
import { nativeDesktop } from "../frame/nativeDesktop";
import { queryScreenState } from "../screen/queryState";
import { ScreenTemplate, type ScreenState } from "../screen/ScreenTemplate";

/** The Settings sections, in page order. */
const SECTIONS = [
  { id: "modules", label: "Modules" },
  { id: "printers", label: "Printers" },
  { id: "integrations", label: "Integrations" },
  { id: "sharing", label: "Sharing and devices" },
  { id: "backups", label: "Backups" },
] as const;

/** Only the desktop app has this section; its choice is saved there (GRE-2207). */
const DESKTOP_SECTION = { id: "notifications", label: "Desktop notifications" } as const;

type Modules = NonNullable<Health["modules"]>;

function Section({ id, label, children }: { id: string; label: string; children: ReactNode }) {
  const headingId = useId();
  return (
    <section id={id} aria-labelledby={headingId} className="pp-settings-section">
      <h2 id={headingId}>{label}</h2>
      {children}
    </section>
  );
}

function Sections({ modules }: { modules: Modules }) {
  const desktop = nativeDesktop();
  return (
    <>
      <Section id="modules" label="Modules">
        <p>Module state comes from the core. Changing a Module keeps saved Builds and history.</p>
        <ModuleList modules={modules} />
      </Section>
      <Section id="printers" label="Printers">
        <PrintersSection />
      </Section>
      {SECTIONS.slice(2).map((s) => (
        <Section key={s.id} id={s.id} label={s.label}>
          {s.id === "integrations" ? <IntegrationsSection /> : s.id === "sharing" ? (
            <DevicesSection />
          ) : <BackupsSection />}
        </Section>
      ))}
      {desktop && (
        <Section id={DESKTOP_SECTION.id} label={DESKTOP_SECTION.label}>
          <DesktopNotificationsSection desktop={desktop} />
        </Section>
      )}
    </>
  );
}

function SectionLinks() {
  return (
    <nav aria-label="Settings sections" className="pp-tabs">
      <ul>
        {[...SECTIONS, ...(nativeDesktop() ? [DESKTOP_SECTION] : [])].map((s) => (
          <li key={s.id}>
            <a className="pp-tab" href={`#${s.id}`}>
              {s.label}
            </a>
          </li>
        ))}
      </ul>
    </nav>
  );
}

const hasData = (state: ScreenState<Modules>) =>
  state.kind === "ready" ||
  ((state.kind === "error" || state.kind === "offline") && state.lastData !== undefined);

/**
 * `/settings`: Modules, printers, integrations, sharing and devices, and backups. Module state is
 * read from GET /health and written through setModule. Printers, integrations, devices and
 * backups call their own routes. Settings stays reachable when a Module is off.
 */
export function SettingsScreen() {
  // The same cached GET /health that useModule reads, seen as its Module list. A core that
  // lists no Modules gives an empty list, which is the empty state.
  const modules = useQuery({ ...healthQuery, select: (health: Health) => health.modules ?? [] });
  const state = queryScreenState(modules, useConnection(), (list) => list.length === 0);
  return (
    <ScreenTemplate
      title="Settings"
      // The section links point into the sections, which exist only once there is data.
      subnav={hasData(state) && <SectionLinks />}
      state={state}
      renderData={(modules) => <Sections modules={modules} />}
      empty={{ message: "This core does not report its Modules, so there is nothing to set yet." }}
    />
  );
}
