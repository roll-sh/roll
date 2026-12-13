import { createContext, useContext, type ReactNode } from "react";

/** Set inside `AppShell`: a page's error or not-found under it fills the content area, not a second shell. */
export const InShell = createContext(false);

export const useInShell = () => useContext(InShell);

/** The dashboard drawer button for a page with its own toolbar. */
export const ShellMenu = createContext<ReactNode>(null);
