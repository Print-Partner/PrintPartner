import { act, cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Command } from "./CommandPalette";
import { NATIVE_COMMAND_EVENT } from "./nativeDesktop";
import { installDesktop } from "./nativeDesktop.test-utils";
import { useNativeMenu } from "./useNativeMenu";

function Menu(props: { screen: string; commands: Command[]; current?: string }) {
  useNativeMenu(props.screen, props.commands, props.current);
  return null;
}

const palette = (today: () => void, builds: () => void): Command[] => [
  { id: "today", label: "Go to Today", run: today },
  { id: "builds", label: "Go to Builds", run: builds },
];

const choose = (id: unknown) =>
  act(() => {
    window.dispatchEvent(new CustomEvent(NATIVE_COMMAND_EVENT, { detail: id }));
  });

afterEach(() => {
  cleanup();
  delete window.__PRINT_PARTNER_NATIVE_DESKTOP__;
});

describe("native Commands menu (GRE-2207)", () => {
  it("mirrors the palette of the screen shown and follows screen changes", () => {
    const desktop = installDesktop();
    const commands = palette(vi.fn(), vi.fn());
    const view = render(<Menu screen="Today" commands={commands} current="today" />);
    expect(desktop.syncMenu).toHaveBeenLastCalledWith({
      screen: "Today",
      commands: [
        { id: "today", label: "Go to Today", current: true },
        { id: "builds", label: "Go to Builds", current: false },
      ],
    });
    view.rerender(<Menu screen="Today" commands={commands} current="today" />);
    expect(desktop.syncMenu).toHaveBeenCalledTimes(1);
    view.rerender(<Menu screen="Builds" commands={commands} current="builds" />);
    expect(desktop.syncMenu).toHaveBeenCalledTimes(2);
    expect(desktop.syncMenu).toHaveBeenLastCalledWith({
      screen: "Builds",
      commands: [
        { id: "today", label: "Go to Today", current: false },
        { id: "builds", label: "Go to Builds", current: true },
      ],
    });
    view.unmount();
    expect(desktop.syncMenu).toHaveBeenLastCalledWith({ screen: "Print Partner", commands: [] });
  });

  it("runs the chosen palette command with the latest closures and ignores unknown ids", () => {
    installDesktop();
    const first = vi.fn();
    const latest = vi.fn();
    const builds = vi.fn();
    const view = render(<Menu screen="Today" commands={palette(first, builds)} />);
    view.rerender(<Menu screen="Today" commands={palette(latest, builds)} />);
    choose("today");
    expect(latest).toHaveBeenCalledTimes(1);
    expect(first).not.toHaveBeenCalled();
    choose("library");
    choose({ id: "builds" });
    expect(builds).not.toHaveBeenCalled();
  });

  it("does nothing outside the desktop app", () => {
    const today = vi.fn();
    render(<Menu screen="Today" commands={palette(today, vi.fn())} />);
    choose("today");
    expect(today).not.toHaveBeenCalled();
  });

  it("keeps the palette working when the desktop refuses a menu", async () => {
    const desktop = installDesktop();
    desktop.syncMenu.mockRejectedValueOnce(new Error("The command list was not accepted"));
    const today = vi.fn();
    render(<Menu screen="Today" commands={palette(today, vi.fn())} />);
    await act(() => Promise.resolve());
    choose("today");
    expect(today).toHaveBeenCalledTimes(1);
  });
});
