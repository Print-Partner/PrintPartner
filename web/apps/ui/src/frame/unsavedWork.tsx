import { createContext, useContext, type ReactNode } from "react";

/** What the user would lose by signing out. `App` fills it in, as a screen owns the edits. */
export interface UnsavedWork {
  isAny: () => boolean;
  /** Names each edit, and follows them as saves land. Shows `none` once nothing is left. */
  list: (none: ReactNode) => ReactNode;
}

const UnsavedWorkContext = createContext<UnsavedWork>({
  isAny: () => false,
  list: (none) => none,
});

export const UnsavedWorkProvider = UnsavedWorkContext.Provider;
export const useUnsavedWork = () => useContext(UnsavedWorkContext);
