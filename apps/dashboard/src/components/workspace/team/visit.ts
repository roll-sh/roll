import { useEffect, useSyncExternalStore } from "react";

/** Away longer than this and coming back is a new visit: a reload or another tab isn't. */
const AWAY = 30 * 60_000;
/** `since`: when the last visit ended. `looked`: when they last looked at what changed. */
export type Visit = { since?: number; last: number; looked?: number };

/** The visit `was` goes on, or a new one begins. Nobody was here before: nothing is new to them. */
export const visited = (was: Visit | null, now: number): Visit => (!was ? { last: now } : now - was.last > AWAY ? { since: was.last, last: now } : { ...was, last: now });

const keyOf = (user: string, project: string) => `roll.visit.${user}.${project}`;
const known = new Map<string, Visit>();
const readers = new Set<() => void>();
function read(key: string): Visit | null {
  try {
    const v = JSON.parse(localStorage.getItem(key) ?? "null") as Visit | null;
    return typeof v?.last === "number" ? v : null;
  } catch {
    return null;
  }
}
function put(key: string, v: Visit) {
  known.set(key, v);
  try {
    localStorage.setItem(key, JSON.stringify(v));
  } catch {
    // Without storage every visit is the first one, and nothing is called new.
  }
  readers.forEach((read) => read());
}

/** When this person was here before, in this browser. */
export function useVisit(user: string | undefined, project: string) {
  const key = user && keyOf(user, project);
  const now = useSyncExternalStore(
    (reader) => {
      readers.add(reader);
      return () => void readers.delete(reader);
    },
    () => (key ? known.get(key) : undefined),
    () => undefined,
  );
  useEffect(() => {
    if (!key) return;
    const here = () => !document.hidden && put(key, visited(read(key), Date.now()));
    here();
    const each = setInterval(here, 60_000);
    document.addEventListener("visibilitychange", here);
    return () => {
      clearInterval(each);
      document.removeEventListener("visibilitychange", here);
    };
  }, [key]);
  return { ...now, look: () => key && put(key, { ...(known.get(key) ?? { last: Date.now() }), looked: Date.now() }) };
}
