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
let counted = false;
let readers = 0;
const listeners = new Set<() => void>();

/** An unread row, as much as says which space it's in. */
export interface UnreadRow {
  id: string;
  repo: string;
  subject: { id: string };
}
/** The newest hundred unread, read only while a space shows its own (`useUnread`). */
let unread: UnreadRow[] | null = null;
let unreadFor = "";
let wanted = 0;
function readUnread() {
  const now = `${count} ${latest}`;
  if (!wanted || !counted || unreadFor === now) return;
  unreadFor = now;
  const got = (rows: UnreadRow[]) => {
    if (unreadFor !== now) return;
    unread = rows;
    for (const l of listeners) l();
  };
  if (!count) return got([]);
  callQuiet<UnreadRow[]>("/v1/code/inbox?unread=true&limit=100").then(got, () => void (unreadFor === now && (unreadFor = "")));
}

/** `marked`: rows were marked here, so which ones are unread changed though their number may not have. */
export function refreshInboxCount(marked = false) {
  void callQuiet<{ unread: number; latest?: number }>("/v1/code/inbox/count").then(
    (c) => {
      counted = true;
      if (marked) unreadFor = "";
      if (c.unread === count && (c.latest ?? 0) === latest) return readUnread();
      count = c.unread;
      latest = c.latest ?? 0;
      for (const l of listeners) l();
      readUnread();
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

/** The inbox reads this alongside `useInboxCount`, which already polls for both values. */
export function useInboxLatest(): number {
  return useSyncExternalStore(subscribe, () => latest, () => 0);
}

/** What's unread, to tell which space it's in (`null`: not read yet, or not `want`ed). */
export function useUnread(want: boolean): UnreadRow[] | null {
  useEffect(() => {
    if (!want) return;
    wanted++;
    readUnread();
    return () => void wanted--;
  }, [want]);
  return useSyncExternalStore(subscribe, () => (want ? unread : null), () => null);
}
