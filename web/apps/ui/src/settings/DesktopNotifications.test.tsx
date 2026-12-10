import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import axe from "axe-core";
import { afterEach, describe, expect, it } from "vitest";
import type { NativeDesktop } from "../frame/nativeDesktop";
import { installDesktop } from "../frame/nativeDesktop.test-utils";
import { DesktopNotificationsSection } from "./DesktopNotificationsSection";

function renderSection(desktop: NativeDesktop) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={client}>
      <main>
        <section aria-labelledby="notifications-heading">
          <h2 id="notifications-heading">Desktop notifications</h2>
          <DesktopNotificationsSection desktop={desktop} />
        </section>
      </main>
    </QueryClientProvider>,
  );
}

const toggle = () =>
  screen.getByRole<HTMLInputElement>("checkbox", { name: "Notify me when a bed is ready to clear" });

const violations = async () =>
  (
    await axe.run(document.body, {
      runOnly: { type: "tag", values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"] },
      rules: { "color-contrast": { enabled: false } },
    })
  ).violations;

afterEach(() => {
  cleanup();
  delete window.__PRINT_PARTNER_NATIVE_DESKTOP__;
});

describe("bed-clear notification opt-in (GRE-2207)", () => {
  it("is off by default, says no file name is shown, and has no axe violations", async () => {
    const desktop = installDesktop();
    renderSection(desktop);
    await waitFor(() => expect(toggle().checked).toBe(false));
    expect(screen.getByText(/names the printer only, never a file, plate or part/)).toBeTruthy();
    expect(await violations()).toEqual([]);
  });

  it("saves the owner's choice through the desktop", async () => {
    const desktop = installDesktop();
    renderSection(desktop);
    await waitFor(() => expect(toggle().checked).toBe(false));
    fireEvent.click(toggle());
    await waitFor(() => expect(toggle().checked).toBe(true));
    expect(desktop.setBedClearNotifications).toHaveBeenCalledWith(true);
  });

  it("explains in-app only, without an alert, when the notification service refused", async () => {
    const desktop = installDesktop({ enabled: true, available: false });
    renderSection(desktop);
    await screen.findByText(/did not accept notifications, so beds to clear show in Today only/);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(await violations()).toEqual([]);
  });

  it("says when the choice was not saved and keeps the old one", async () => {
    const desktop = installDesktop();
    desktop.setBedClearNotifications.mockRejectedValueOnce("The choice could not be saved");
    renderSection(desktop);
    await waitFor(() => expect(toggle().checked).toBe(false));
    fireEvent.click(toggle());
    expect((await screen.findByRole("alert")).textContent).toBe("The choice was not saved. Try again.");
    expect(toggle().checked).toBe(false);
  });
});
