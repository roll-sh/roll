import { useSyncExternalStore } from "react";
import type { Jump } from "./jump";

/**
 * The dashboard pages this browser opened last (⌘K lists them before anything is typed, as
 * Linear's and Vercel's do). Kept in localStorage; only what's still a ⌘K target is shown, so a
 * deleted resource drops out by itself.
 */
const KEY = "roll.recent-places";
const KEEP = 8;
const EMPTY: readonly string[] = [];
let recent: readonly string[] | null = null;
const listeners = new Set<() => void>();

function read(): readonly string[] {
  if (recent) return recent;
  try {
    const raw = JSON.parse(window.localStorage.getItem(KEY) ?? "[]");
    recent = Array.isArray(raw) ? raw.filter((h): h is string => typeof h === "string") : EMPTY;
  } catch {
    recent = EMPTY;
  }
  return recent;
}

/** A page just opened: its path and query (`/dashboard/streams?stream=…`). */
export function rememberPlace(href: string) {
  const now = read();
  if (now[0] === href) return;
  recent = [href, ...now.filter((h) => h !== href)].slice(0, KEEP);
  try {
    window.localStorage.setItem(KEY, JSON.stringify(recent));
  } catch {
    // Storage full or blocked: kept for this visit.
  }
  for (const l of listeners) l();
}

export function useRecentPlaces(): readonly string[] {
  return useSyncExternalStore(
    (l) => (listeners.add(l), () => listeners.delete(l)),
    read,
    () => EMPTY,
  );
}

/**
 * The recent pages that are still ⌘K targets, newest first, without the page open now (`here`):
 * a page with a query matches its target exactly, or by its path when no target has the query.
 */
export function recentJumps(targets: readonly Jump[], places: readonly string[], here: string, max = 5): Jump[] {
  const byHref = new Map<string, Jump>();
  for (const t of targets) if ("href" in t && !byHref.has(t.href)) byHref.set(t.href, t);
  const out: Jump[] = [];
  const seen = new Set<string>();
  for (const h of places) {
    if (h === here) continue;
    const j = byHref.get(h) ?? byHref.get(h.split("?")[0]);
    if (!j || seen.has(j.id)) continue;
    seen.add(j.id);
    out.push(j);
    if (out.length === max) break;
  }
  return out;
}
