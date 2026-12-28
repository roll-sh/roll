/**
 * What a public page's frame remembers for someone signed in (lib/public-sheet.ts): whether the
 * sidebar beside it is kept open, and the dashboard page it lies on. Apart from what the router needs, which every page loads.
 */
import { useSyncExternalStore } from "react";

const WIDTH = "roll.public.sidebar.whole";
const FROM = "roll.sheet.from";
const read = (s: () => Storage, key: string) => {
  try {
    return s().getItem(key);
  } catch {
    return null;
  }
};
const write = (s: () => Storage, key: string, v: string) => {
  try {
    s().setItem(key, v);
  } catch {}
};

let slim = typeof window === "undefined" || read(() => localStorage, WIDTH) !== "1";
const listeners = new Set<() => void>();
const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => void listeners.delete(l);
};
export function setSlim(next: boolean) {
  slim = next;
  write(() => localStorage, WIDTH, next ? "0" : "1");
  listeners.forEach((l) => l());
}
export const slimNow = () => slim;
export const useSlim = () => useSyncExternalStore(subscribe, slimNow, () => true);

/** The dashboard page under the sheet: `index` is its place in the tab's history. */
export type From = { href: string; name: string; index: number };
export const historyIndex = (): number => (window.history.state as { __TSR_index?: number } | null)?.__TSR_index ?? 0;
let from: From | null = null;
export function cameFrom(): From | null {
  if (typeof window === "undefined") return null;
  try {
    return (from ??= JSON.parse(read(() => sessionStorage, FROM) ?? "null") as From | null);
  } catch {
    return null;
  }
}
export function wasAt(next: From) {
  from = next;
  write(() => sessionStorage, FROM, JSON.stringify(next));
}
