import { useEffect, useSyncExternalStore } from "react";

/** One thing the opened page can do or show, as ⌘K, the `?` list and its key read it. */
export type Offer = { id: string; name: string; also?: string; /** Pressed while nobody types, does it. */ letter?: string; /** Where the page is already. */ here?: boolean; run: () => void };
/** Something that's open: what it's called, and what it offers right now. */
export type Opened = { /** The card it's of. */ card?: string; name: string; offers: readonly Offer[] };

/** The page over the canvas, and the project under it. Where both want a letter it's the page's. */
const slots: { page: Opened | null; project: Opened | null } = { page: null, project: null };
let all: readonly Opened[] = [];
const readers = new Set<() => void>();
function put(slot: keyof typeof slots, now: Opened | null) {
  slots[slot] = now;
  all = [slots.page, slots.project].filter((o) => o !== null);
  readers.forEach((read) => read());
}

/** The open page, or the project, says what it offers; gives back how to take that away again. */
export function offer(slot: keyof typeof slots, now: Opened) {
  put(slot, now);
  return () => {
    if (slots[slot] === now) put(slot, null);
  };
}
/** The page that's open over the canvas. */
export const opened = () => slots.page;
/** What a letter does now. */
export const offerAt = (letter: string) => all.flatMap((o) => o.offers).find((o) => o.letter === letter);
const subscribe = (read: () => void) => {
  readers.add(read);
  return () => void readers.delete(read);
};
const fields = "input, textarea, select, [contenteditable], [role=dialog], [role=alertdialog], [role=menu], [role=listbox], .xterm";
const over = ":is([role=dialog], [role=alertdialog], [role=menu]):not([inert], [inert] *, [aria-hidden=true] *)";
/** Whether a key (or a paste) is somebody else's: a field's, or a dialog's or a menu's that's open, wherever the focus is. Then neither the page nor the canvas takes it. */
export const keyTaken = (e: Event & Partial<Pick<KeyboardEvent, "metaKey" | "ctrlKey" | "altKey">>) =>
  e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || !!(e.target as HTMLElement | null)?.closest?.(fields) || !!document.querySelector(over);
/** The letters of what's offered, until the pages' code is here and listens to them with a page's own keys (resource/pages.tsx): one pressed before that isn't lost. */
export function useLetters() {
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      const at = !e.repeat && !keyTaken(e) && offerAt(e.key);
      if (!at) return;
      e.preventDefault();
      at.run();
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, []);
}
export const useOpened = () => useSyncExternalStore(subscribe, opened, () => null);
/** The open page and the project, in that order. */
export const useOffered = () => useSyncExternalStore(subscribe, () => all, () => none);
const none: readonly Opened[] = [];
