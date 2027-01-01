/**
 * The gateway popup's open and closed, from anywhere on the surface (the card, an account's
 * Connect, a test). Its own module so what opens it doesn't import the popup.
 */

import { useSyncExternalStore } from "react";

export type GatewayTab = "overview" | "usage" | "accounts" | "machines" | "orgs" | "connect" | "log" | "settings";

let state: { open: boolean; tab: GatewayTab } = { open: false, tab: "overview" };
const listeners = new Set<() => void>();
const set = (next: typeof state) => {
  state = next;
  for (const f of listeners) f();
};
const subscribe = (f: () => void) => (listeners.add(f), () => void listeners.delete(f));

/** Open the gateway's popup on `tab`. */
export function openGatewayPopup(tab: GatewayTab = "overview") {
  closeGatewayMe();
  set({ open: true, tab });
}

export function closeGatewayPopup() {
  if (state.open) set({ ...state, open: false });
}

export const setGatewayTab = (tab: GatewayTab) => set({ ...state, tab });

export const useGatewayPopup = () => useSyncExternalStore(subscribe, () => state, () => state);

/**
 * "Your model access" (docs/code/gateway.md): the person's own page, in the same frame as the
 * gateway's popup. `owner`: whose gateway (unset: the person's, found among the owners they reach).
 */
let me: { open: boolean; owner?: string } = { open: false };
const meListeners = new Set<() => void>();
const setMe = (next: typeof me) => {
  me = next;
  for (const f of meListeners) f();
};
const subscribeMe = (f: () => void) => (meListeners.add(f), () => void meListeners.delete(f));

/** Open "Your model access" (over the gateway's popup, which closes: the same place, the other view). */
export function openGatewayMe(owner?: string) {
  closeGatewayPopup();
  setMe({ open: true, ...(owner ? { owner } : {}) });
}

export function closeGatewayMe() {
  if (me.open) setMe({ ...me, open: false });
}

export const useGatewayMe = () => useSyncExternalStore(subscribeMe, () => me, () => me);
