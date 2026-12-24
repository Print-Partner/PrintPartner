import { useEffect, useRef, type RefObject } from "react";

/** The user left before this request, or its next try, was sent. */
export class LeftScreen extends Error {
  constructor() {
    super("You left before this was sent");
    this.name = "LeftScreen";
  }
}

/** Whether the component that pressed is still on screen. A mutation outlives it. */
export function useHere(): RefObject<boolean> {
  const here = useRef(false);
  useEffect(() => {
    here.current = true;
    return () => {
      here.current = false;
    };
  }, []);
  return here;
}

/**
 * Sends only while the user is `here`, so a request that waits, for its turn or its next try,
 * does not start after they left. One that is on its way still finishes.
 */
export const whileHere = <V, R>(
  here: RefObject<boolean>,
  send: (variables: V) => Promise<R>,
  shouldRetry: (failures: number, error: Error) => boolean,
) => ({
  mutationFn: (variables: V) =>
    here.current ? send(variables) : Promise.reject<R>(new LeftScreen()),
  retry: (failures: number, error: Error) => here.current && shouldRetry(failures, error),
});
