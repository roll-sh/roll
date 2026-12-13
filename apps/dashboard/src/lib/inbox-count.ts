import { useEffect, useSyncExternalStore } from "react";
import { callQuiet } from "./roll-api";

/**
 * The sidebar's count of unread inbox rows (`GET /v1/code/inbox/count`), shared by every page: read
 * when the first reader mounts, every minute while the tab shows, when it comes back, and when the
 * inbox marks something (`refreshInboxCount`). Zero while it loads, for someone roll code doesn't
 * know, or when the call fails. Kept off `code-api` (the sidebar is on every page).
 */
const EVERY_MS = 60_000;
let count = 0;
// When the newest row that isn't done changed (unix ms): it moves for a new reply on a row that
// was unread already, which the count doesn't show.
let latest = 0;
let readers = 0;
const listeners = new Set<() => void>();

export function refreshInboxCount() {
  void callQuiet<{ unread: number; latest?: number }>("/v1/code/inbox/count").then(
    (c) => {
      if (c.unread === count && (c.latest ?? 0) === latest) return;
      count = c.unread;
      latest = c.latest ?? 0;
      for (const l of listeners) l();
    },
    () => {},
  );
}

function subscribe(l: () => void) {
  listeners.add(l);
  return () => void listeners.delete(l);
}

export function useInboxCount(): number {
  useEffect(() => {
    if (readers++ === 0) refreshInboxCount();
    const timer = setInterval(() => document.visibilityState === "visible" && refreshInboxCount(), EVERY_MS);
    const back = () => document.visibilityState === "visible" && refreshInboxCount();
    document.addEventListener("visibilitychange", back);
    return () => {
      readers--;
      clearInterval(timer);
      document.removeEventListener("visibilitychange", back);
    };
  }, []);
  return useSyncExternalStore(subscribe, () => count, () => 0);
}

/** When the newest row that isn't done changed, kept with the count (read as `useInboxCount`). */
export function useInboxLatest(): number {
  useInboxCount();
  return useSyncExternalStore(subscribe, () => latest, () => 0);
}
