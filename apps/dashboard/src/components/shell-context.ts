import { useLocation } from "@tanstack/react-router";
import { createContext, useContext, type ReactNode } from "react";

/** Set inside `AppShell`: a page's error or not-found under it fills the content area, not a second shell. */
export const InShell = createContext(false);

export const useInShell = () => useContext(InShell);

/** The dashboard drawer button for a page with its own toolbar. */
export const ShellMenu = createContext<ReactNode>(null);

/** Closes that drawer: for what the page itself draws in it (the space's lists). */
export const CloseShellMenu = createContext<() => void>(() => {});

/** The address of a page that's only drawn for its picture (desks/ahead.tsx): `AppShell` is the page's panel alone then, with no sidebar, keys or dialogs. */
export const Pictured = createContext<string | null>(null);

/** The path of the page this is part of. */
export function usePagePath() {
  const pictured = useContext(Pictured);
  const pathname = useLocation({ select: (l) => l.pathname });
  return pictured ?? pathname;
}
