import { useEffect, useRef } from "react";
import type { Command } from "./CommandPalette";
import { NATIVE_COMMAND_EVENT, nativeDesktop } from "./nativeDesktop";

const EMPTY = { screen: "Print Partner", commands: [] };

/**
 * Mirrors the palette into the desktop's Commands menu: the list is sent again whenever the
 * screen or a command's label changes, and a chosen item runs the palette command with that
 * id. `current` is the id of the palette's Go to for the screen shown.
 */
export function useNativeMenu(screen: string, commands: readonly Command[], current?: string) {
  const desktop = nativeDesktop();
  const latest = useRef(commands);
  useEffect(() => {
    latest.current = commands;
  });
  const menu = JSON.stringify({
    screen,
    commands: commands.map((c) => ({ id: c.id, label: c.label, current: c.id === current })),
  });
  useEffect(() => {
    // A refused or failed sync leaves the last menu; the palette still works.
    desktop?.syncMenu(JSON.parse(menu)).catch(() => undefined);
  }, [desktop, menu]);
  // Signed out or on setup, no palette is shown, so the menu offers nothing.
  useEffect(() => () => void desktop?.syncMenu(EMPTY).catch(() => undefined), [desktop]);
  useEffect(() => {
    if (!desktop) return;
    const run = (event: Event) => {
      const id: unknown = (event as CustomEvent<unknown>).detail;
      latest.current.find((c) => c.id === id)?.run();
    };
    window.addEventListener(NATIVE_COMMAND_EVENT, run);
    return () => window.removeEventListener(NATIVE_COMMAND_EVENT, run);
  }, [desktop]);
}
