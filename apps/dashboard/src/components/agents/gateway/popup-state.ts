/**
 * The gateway popup's open and closed, from anywhere on the surface (the card, an account's
 * Connect, a test). Its own module so what opens it doesn't import the popup.
 */

import { useSyncExternalStore } from "react";

export type GatewayTab = "overview" | "usage" | "accounts" | "machines" | "connect" | "log" | "settings";

let state: { open: boolean; tab: GatewayTab } = { open: false, tab: "overview" };
const listeners = new Set<() => void>();
const set = (next: typeof state) => {
  state = next;
  for (const f of listeners) f();
};
const subscribe = (f: () => void) => (listeners.add(f), () => void listeners.delete(f));

/** Open the gateway's popup on `tab`. */
export function openGatewayPopup(tab: GatewayTab = "overview") {
  set({ open: true, tab });
}

export function closeGatewayPopup() {
  if (state.open) set({ ...state, open: false });
}

export const setGatewayTab = (tab: GatewayTab) => set({ ...state, tab });

export const useGatewayPopup = () => useSyncExternalStore(subscribe, () => state, () => state);
