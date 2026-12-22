/**
 * The order a person puts the sidebar's lists in (docs/code/agents-design.md, "The sidebar"): its
 * bots, and each context's projects. A list keeps the order it makes for itself until someone
 * drags a row; from then on what they placed stays where they put it, and whatever comes later
 * follows after. Kept per browser: where a row stands, never what anyone may do.
 */

import { useSyncExternalStore } from "react";

const KEY = "roll.sidebar.order";
type Orders = Record<string, string[]>;
const NONE: Orders = {};

let raw: string | null = null;
let orders: Orders = NONE;
const listeners = new Set<() => void>();

/** What's kept, parsed again only when it changed (another tab may have moved something). */
function read(): Orders {
  let now = raw;
  try {
    now = localStorage.getItem(KEY);
  } catch {
    // No storage (a private window): an order lasts until the page closes.
    return orders;
  }
  if (now === raw) return orders;
  raw = now;
  try {
    const v: unknown = JSON.parse(now ?? "{}");
    orders = Object.fromEntries(Object.entries(v && typeof v === "object" ? v : {}).filter((e): e is [string, string[]] => Array.isArray(e[1]) && e[1].every((x) => typeof x === "string")));
  } catch {
    orders = NONE;
  }
  return orders;
}

const subscribe = (l: () => void) => {
  listeners.add(l);
  addEventListener("storage", l);
  return () => {
    listeners.delete(l);
    removeEventListener("storage", l);
  };
};

/** Keep `ids` as `list`'s order; `null` lets it arrange itself again. */
export function arrange(list: string, ids: string[] | null) {
  const { [list]: _, ...rest } = read();
  orders = ids ? { ...rest, [list]: ids } : rest;
  try {
    const next = JSON.stringify(orders);
    localStorage.setItem(KEY, next);
    raw = next;
  } catch {}
  listeners.forEach((l) => l());
}

const EMPTY: string[] = [];
/** The ids someone placed in `list`, in their order; none until they do. */
export function useArranged(list: string): string[] {
  return useSyncExternalStore(subscribe, () => read()[list] ?? EMPTY, () => EMPTY);
}

/** `rows` (in the order the list makes for itself) with the placed ones first, as they were placed. */
export function inOrder<T>(rows: readonly T[], placed: readonly string[], id: (r: T) => string): T[] {
  if (!placed.length) return [...rows];
  const at = new Map(placed.map((x, i) => [x, i]));
  const rank = (r: T) => at.get(id(r)) ?? placed.length;
  return rows.map((r, i) => ({ r, i })).sort((a, b) => rank(a.r) - rank(b.r) || a.i - b.i).map((x) => x.r);
}

/**
 * What to keep once the rows on screen stand as `shown` (one of them just moved): those, then the
 * rest of `all` behind them. It ends at the last row that has a place (`placed`, one the list
 * always leads with, or the one moved), so a row that only came out for now isn't pinned there.
 */
export function placedAfter(shown: readonly string[], all: readonly string[], has: (id: string) => boolean): string[] {
  const seen = new Set(shown);
  const next = [...shown, ...all.filter((x) => !seen.has(x))];
  return next.slice(0, next.findLastIndex(has) + 1);
}
