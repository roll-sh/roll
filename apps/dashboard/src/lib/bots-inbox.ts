/**
 * The viewer's Needs you (docs/code/bots.md §10.2.7) as one store: the inbox page shows it, the
 * sidebar's Bots row counts it. It follows `bot_request` events from whichever owners' streams a
 * page holds (`bots-events.ts`): a request that moved on leaves at once, a new one is read in. It's
 * read every 30 s too while someone is signed in and the tab is visible, except while a page
 * follows every owner live (Needs you, the bots list), and at once after an answer. Where this
 * roll has no bots the count is 0 and nothing shows.
 */

import { useEffect, useSyncExternalStore } from "react";
import type { InboxItem } from "./bots-api";
import { inboxFollowed, onAnyBot, type BotLiveEvent } from "./bots-events";

export interface InboxState {
  status: "idle" | "loading" | "ready" | "absent" | "error";
  items: InboxItem[];
  error: string | null;
}

let state: InboxState = { status: "idle", items: [], error: null };
const listeners = new Set<() => void>();
const set = (next: Partial<InboxState>) => {
  state = { ...state, ...next };
  listeners.forEach((l) => l());
};
let users = 0;
let timer: ReturnType<typeof setInterval> | undefined;
let reading: Promise<void> | null = null;
let again = false;
const closedDuringRead = new Set<string>();

/** A refresh requested during a read needs a newer snapshot. Coalesce those into one more read. */
export function refreshInbox(): Promise<void> {
  if (reading) again = true;
  else reading = readInbox();
  return reading;
}

async function readInbox() {
  do {
    again = false;
    try {
      const { viewerBots } = await import("./bots-api");
      const items = await viewerBots.inbox();
      if (again) continue;
      if (items === null) set({ status: "absent", items: [], error: null });
      else set({ status: "ready", items: oldestFirst(items.filter((i) => !closedDuringRead.has(i.request.id))), error: null });
    } catch (e) {
      if (!again) set({ status: state.status === "ready" ? "ready" : "error", error: e instanceof Error ? e.message : String(e) });
    }
  } while (again);
  closedDuringRead.clear();
  reading = null;
}

/** Take an answered item out at once (the page's collapse), before the next read says so. */
export function dropInboxItem(request: string) {
  // Session updates repeat closed requests. Filter them out of an in-flight read
  // without starting another read for each update.
  if (reading) closedDuringRead.add(request);
  const items = state.items.filter((i) => i.request.id !== request);
  if (items.length !== state.items.length) set({ items });
}
/** Put it back (the answer failed, or Undo). */
export function restoreInboxItem(item: InboxItem) {
  if (state.items.some((i) => i.request.id === item.request.id)) return;
  set({ items: oldestFirst([...state.items, item]) });
}

export const oldestFirst = (items: InboxItem[]) => [...items].sort((a, b) => a.request.created_at - b.request.created_at);

const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => listeners.delete(l);
};

let soon: ReturnType<typeof setTimeout> | undefined;
/**
 * A request's event: one already shown is kept as it is now (gone once it isn't open); a new open
 * one is read in with the rest (the route knows whether this viewer may answer it).
 */
export function applyInboxEvent(ev: BotLiveEvent) {
  if (ev.type !== "bot_request") return;
  const item = ev.item;
  if (item.request.state !== "open") return dropInboxItem(item.request.id);
  const shown = state.items.find((i) => i.request.id === item.request.id);
  if (shown) {
    if (JSON.stringify(shown) !== JSON.stringify(item)) set({ items: state.items.map((i) => (i === shown ? item : i)) });
    return;
  }
  clearTimeout(soon);
  soon = setTimeout(() => void refreshInbox(), 250);
}

let off: (() => void) | null = null;

/** The inbox, read while `on` (someone signed in). */
export function useInbox(on: boolean): InboxState {
  const s = useSyncExternalStore(subscribe, () => state, () => state);
  useEffect(() => {
    if (!on) return;
    users++;
    if (users === 1) {
      void refreshInbox();
      off = onAnyBot((ev) => applyInboxEvent(ev));
      timer = setInterval(() => document.visibilityState === "visible" && !inboxFollowed() && void refreshInbox(), 30_000);
    }
    return () => {
      users--;
      if (!users) {
        clearInterval(timer);
        off?.();
        off = null;
      }
    };
  }, [on]);
  return s;
}

/** For tests. */
export function resetInbox(next: Partial<InboxState> = {}) {
  state = { status: "idle", items: [], error: null, ...next };
  listeners.forEach((l) => l());
}
