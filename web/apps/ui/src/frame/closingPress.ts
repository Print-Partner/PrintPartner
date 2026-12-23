import { useLayoutEffect } from "react";

/** How long after a press, and how near it, a click still counts as its double click. */
const DOUBLE_CLICK_MS = 600;
const DOUBLE_CLICK_PX = 24;

const keyOf = (event: KeyboardEvent) => event.code || event.key;

/**
 * Keeps the press that closed a dialog or sheet from also acting on the page behind it. After the
 * dialog unmounts, a key held since then does nothing until that key is let go, and neither
 * does the second click of a double click. Other keys and clicks work at once. The listeners go
 * once nothing is held and the double click has had its time, or when the window loses focus.
 */
export function useClosingPress() {
  useLayoutEffect(() => {
    const listeners = new AbortController();
    const held = new Set<string>();
    let press: { x: number; y: number; at: number } | null = null;
    let closed = false;
    const endIfDone = () => {
      if (closed && held.size === 0 && !press) listeners.abort();
    };
    const swallow = (event: Event) => {
      event.preventDefault();
      event.stopPropagation();
    };
    const release = (key: string) => {
      held.delete(key);
      endIfDone();
    };
    const listen = <K extends keyof DocumentEventMap>(
      type: K,
      run: (event: DocumentEventMap[K]) => void,
    ) => document.addEventListener(type, run, { capture: true, signal: listeners.signal });

    listen("keydown", (event) => {
      const key = keyOf(event);
      if (!closed) held.add(key);
      else if (event.repeat && held.has(key)) swallow(event);
      else release(key);
    });
    listen("keyup", (event) => release(keyOf(event)));
    listen("pointerdown", (event) => {
      if (!closed) press = { x: event.clientX, y: event.clientY, at: performance.now() };
    });
    listen("click", (event) => {
      // A click made with the keyboard has detail 0.
      if (!closed || !press || event.detail === 0) return;
      const { x, y } = press;
      if (Math.hypot(event.clientX - x, event.clientY - y) <= DOUBLE_CLICK_PX) swallow(event);
    });
    const onBlur = () => {
      held.clear();
      endIfDone();
    };
    window.addEventListener("blur", onBlur, { signal: listeners.signal });

    return () => {
      closed = true;
      const left = press ? press.at + DOUBLE_CLICK_MS - performance.now() : 0;
      if (left > 0)
        setTimeout(() => {
          press = null;
          endIfDone();
        }, left);
      else press = null;
      endIfDone();
    };
  }, []);
}
