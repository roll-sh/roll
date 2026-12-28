/** The page a bot is asked beside (`lib/here.ts` puts it in the message). */
import { useLocation } from "@tanstack/react-router";
import { useEffect, useSyncExternalStore } from "react";
import type { Here } from "./here";

let said: Here | null = null;
const listeners = new Set<() => void>();
const say = (next: Here | null) => {
  said = next;
  for (const f of listeners) f();
};

/** A page says what it shows, better than its title and address can; until it goes. */
export function useSayHere(name: string | null, what?: string) {
  const href = useLocation({ select: (l) => l.pathname });
  useEffect(() => {
    if (!name) return;
    const mine: Here = { name, href, ...(what ? { what } : {}) };
    say(mine);
    return () => {
      if (said === mine) say(null);
    };
  }, [name, what, href]);
}

const subscribe = (f: () => void) => {
  listeners.add(f);
  // A page without words of its own: its title, once its data has named it (`useTitle`).
  const watch = new MutationObserver(f);
  watch.observe(document.head, { subtree: true, childList: true, characterData: true });
  return () => {
    listeners.delete(f);
    watch.disconnect();
  };
};
const title = () => document.title.replace(/ · roll$/, "");

/** The page behind a bot's panel, or null where there's nothing to say: Home, and the bots' own pages. */
export function useHere(): Here | null {
  const pathname = useLocation({ select: (l) => l.pathname });
  const own = useSyncExternalStore(subscribe, () => said, () => null);
  const named = useSyncExternalStore(subscribe, title, () => "");
  if (/^\/dashboard(\/bots(\/.*)?)?\/?$/.test(pathname)) return null;
  if (own?.href === pathname) return own;
  return named && named !== "roll" ? { name: named, href: pathname } : null;
}
