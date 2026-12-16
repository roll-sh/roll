/**
 * Pages that show bots at work follow them on their owners' agents streams (`bot`, `bot_session`,
 * `bot_request`): the one connection per owner the agents surface uses (`clientFor`), held while
 * the page is open, never a second one. A page keeps a slow read only for while a stream is down
 * (`useBotStream` says whether all of them are live). A repo's pages follow its own event stream
 * instead (`RepoLive`, `useRepoBotEvents`), which a reader who isn't the bot owner's member may open.
 *
 * Events are whole records (the latest read wins: `newer`): a page sets what it shows only when the
 * record moved on, so an event that repeats what's shown changes nothing and nothing re-animates.
 */

import { useEffect, useRef, useState } from "react";
import type { AgentsClient } from "./agents-client";
import { setInboxLive, type BotLiveEvent } from "./bots-events";

/** A stream this caller can't open (not a member, no agents here): stop asking, poll instead. */
const refused = (c: AgentsClient) => {
  const s = c.getSnapshot();
  return s.conn === "error" && (s.errorStatus === 401 || s.errorStatus === 403 || s.errorStatus === 404);
};

/**
 * Follow `owners`' bots events while mounted. `on` gets each (the newest `on`, not the first).
 * Returns whether every owner's stream is live. `inbox`: this page follows every owner the viewer
 * answers for, so Needs you's store stops polling while it's live.
 */
export function useBotStream(owners: readonly string[], on: (ev: BotLiveEvent, owner: string) => void, inbox = false): boolean {
  const handler = useRef(on);
  handler.current = on;
  const [live, setLive] = useState(false);
  const key = [...new Set(owners.filter(Boolean))].sort().join(",");
  useEffect(() => {
    const names = key ? key.split(",") : [];
    if (!names.length) return setLive(false);
    let gone = false;
    let counted = false;
    const undo: (() => void)[] = [];
    void import("./agents-client").then(({ clientFor }) => {
      if (gone) return;
      const clients = names.map((n) => clientFor(n));
      const look = () => {
        const all = clients.every((c) => c.getSnapshot().conn === "live");
        setLive(all);
        if (inbox && all !== counted) {
          counted = all;
          setInboxLive(all ? 1 : -1);
        }
      };
      for (const c of clients) {
        let release: (() => void) | null = c.hold();
        undo.push(() => release?.());
        undo.push(c.onBot((ev) => handler.current(ev as unknown as BotLiveEvent, c.owner)));
        undo.push(
          c.subscribe(() => {
            // Refused for good: let it go (the page's slow read carries on).
            if (release && refused(c)) {
              release();
              release = null;
            }
            look();
          }),
        );
      }
      look();
    });
    return () => {
      gone = true;
      undo.forEach((f) => f());
      if (counted) setInboxLive(-1);
      setLive(false);
    };
  }, [key, inbox]);
  return live;
}

/**
 * Read `read` every `every` ms while the tab shows and `live` is false: the slow fallback for a
 * page whose stream is down. Nothing runs while the stream is live.
 */
export function usePollWhenDown(live: boolean, read: () => void, every = 30_000) {
  const fn = useRef(read);
  fn.current = read;
  useEffect(() => {
    if (live) return;
    const t = window.setInterval(() => document.visibilityState === "visible" && fn.current(), every);
    return () => window.clearInterval(t);
  }, [live, every]);
}

type ReadTime = { updated_at: number | null; as_of?: number };

/** Compare server read times even when one record is a summary and the other is a full session. */
export function readOrder(a: ReadTime, b: ReadTime): number {
  if (a.as_of != null && b.as_of != null && a.as_of !== b.as_of) return a.as_of - b.as_of;
  return (a.updated_at ?? 0) - (b.updated_at ?? 0);
}

/**
 * Whether `next` moved on from `shown`: read later by the server (`as_of`, when both say), else
 * newer, or the same time with other contents. Records arrive out of order (a read answered after
 * an event, two events made at once), and `updated_at` is in seconds and stays put through a
 * step or a report: by it alone, the older of two records can win and stay on screen.
 */
export function newer<T extends ReadTime>(shown: T | null | undefined, next: T): boolean {
  if (!shown) return true;
  if (shown === next) return false;
  const order = readOrder(next, shown);
  return order > 0 || (order === 0 && JSON.stringify(next) !== JSON.stringify(shown));
}
