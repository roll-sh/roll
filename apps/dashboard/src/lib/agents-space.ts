/**
 * What the space's sidebar shares with the page beside it. The page has the live client, so it says
 * how many wait and run, and draws its machines and threads into the place the sidebar keeps for them.
 */
import { useSyncExternalStore } from "react";

export interface Space {
  /** Threads waiting on you, and working. Unset until the page has loaded. */
  needs?: number;
  running?: number;
  machines?: number;
  /** Automations' notices nobody has seen. */
  notices?: number;
  /** Where the page draws its lists: the newest one there (a phone's drawer over the hidden sidebar). */
  slot: HTMLElement | null;
}

let state: Space = { slot: null };
let slots: HTMLElement[] = [];
const listeners = new Set<() => void>();
const subscribe = (f: () => void) => (listeners.add(f), () => void listeners.delete(f));

function set(next: Partial<Space>) {
  if (Object.entries(next).every(([k, v]) => state[k as keyof Space] === v)) return;
  state = { ...state, ...next };
  for (const f of listeners) f();
}

export const saySpace = (counts: Omit<Space, "slot">) => set(counts);

/** A `ref` for the place kept for the page's lists. */
export function spaceSlot(el: HTMLElement | null) {
  if (!el) return;
  slots = [...slots, el];
  set({ slot: el });
  return () => {
    slots = slots.filter((x) => x !== el);
    set({ slot: slots.at(-1) ?? null });
  };
}

const EMPTY: Space = { slot: null };
export const useSpace = () => useSyncExternalStore(subscribe, () => state, () => EMPTY);
