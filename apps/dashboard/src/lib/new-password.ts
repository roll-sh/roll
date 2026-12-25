import { useSyncExternalStore } from "react";
import { subscribeToken } from "./code-token";

/**
 * The password a cluster was just made with, for whoever made it. It's in that one answer only, which
 * comes on the canvas, before the cluster's page is open. It stays in this tab's memory until they have
 * it, sign out or load the page again: never in the browser's storage, an address or a log.
 */
const held = new Map<string, string>();
const readers = new Set<() => void>();
/** Whoever is signed in: another one's answer is never kept for this one. */
let era = 0;
const tell = () => readers.forEach((r) => r());
if (typeof window !== "undefined")
  subscribeToken(() => {
    era++;
    held.clear();
    tell();
  });

/** Asked before it's made: what it answers keeps the password, if the same person is still there. */
export function holdsPassword() {
  const asked = era;
  return (id: string, password: string | undefined) => {
    if (!password || asked !== era) return;
    held.set(id, password);
    tell();
  };
}
export const dropPassword = (id: string) => void (held.delete(id) && tell());
const subscribe = (r: () => void) => (readers.add(r), () => void readers.delete(r));
export const useNewPassword = (id: string) => useSyncExternalStore(subscribe, () => held.get(id), () => undefined);
