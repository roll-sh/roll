/**
 * roll bots' events on the owners' agents streams (`bot`, `bot_session`, `bot_request`; http-api.md,
 * Agents "Events"), as one small registry the app shell may import: the agents client hands every
 * one here (`agents-client.ts`), whichever page holds its stream, and Needs you's store and the
 * sidebar's count listen (`bots-inbox.ts`). Pages hold the streams through `bots-live.ts`.
 */

import type { BotRow, InboxItem, ScheduledAsk, SessionView } from "./bots-api";

export type BotLiveEvent =
  | { type: "bot"; bot: BotRow }
  | { type: "bot_session"; session: SessionView }
  | { type: "bot_request"; item: InboxItem }
  /** A routine made, changed, run, skipped or parked; `deleted` once it's removed (§5.12). */
  | { type: "bot_routine"; routine: ScheduledAsk | { id: string; bot: string; deleted: true } };

const listeners = new Set<(ev: BotLiveEvent, owner: string) => void>();

/** Every owner's bots events, from whichever streams are held. */
export function onAnyBot(fn: (ev: BotLiveEvent, owner: string) => void): () => void {
  listeners.add(fn);
  return () => void listeners.delete(fn);
}

/** From the agents client: one of `owner`'s stream's bots events. */
export function emitBot(ev: { type: string } & Record<string, unknown>, owner: string) {
  for (const l of listeners) l(ev as unknown as BotLiveEvent, owner);
}

/**
 * Whether Needs you is followed live: a page that holds the streams of every owner the viewer
 * answers for (Needs you, the bots list) says so while all of them are live, and the inbox stops
 * polling then (and polls again, slowly, when one drops).
 */
let inboxLive = 0;
const liveListeners = new Set<() => void>();
export function setInboxLive(delta: 1 | -1) {
  inboxLive = Math.max(0, inboxLive + delta);
  liveListeners.forEach((l) => l());
}
export const inboxFollowed = () => inboxLive > 0;
export function onInboxLive(fn: () => void): () => void {
  liveListeners.add(fn);
  return () => void liveListeners.delete(fn);
}
