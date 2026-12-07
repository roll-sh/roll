/**
 * Pages that show bots at work follow them on their owners' agents streams (`bot`, `bot_session`,
 * `bot_request`): the one connection per owner the agents surface uses (`clientFor`), held while
 * the page is open, never a second one. A page keeps a slow read only for while a stream is down
 * (`useBotStream` says whether all of them are live). A repo's pages follow its own event stream
 * instead (`RepoLive`, `useRepoBotEvents`), which a reader who isn't the bot owner's member may open.
 *
 * Events are whole records (newest `updated_at` wins): a page sets what it shows only when the
 * record moved on, so an event that repeats what's shown changes nothing and nothing re-animates.
 */

import { useEffect, useRef, useState } from "react";
import type { Request, RequestResponse } from "./agents-api";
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

/** Whether `next` moved on from `shown` (newer, or the same time with other contents). */
export function newer<T extends { updated_at: number }>(shown: T | null | undefined, next: T): boolean {
  if (!shown) return true;
  if (next.updated_at !== shown.updated_at) return next.updated_at > shown.updated_at;
  return JSON.stringify(next) !== JSON.stringify(shown);
}

/** A question the bot's own thread asks mid-turn (`roll:ask`, a provider's question), answerable in place. */
export interface ThreadQuestion {
  request: Request;
  respond: (response: RequestResponse) => Promise<unknown>;
}

/**
 * The pending request of a bot session's thread, from the daemon's mirror (§2.3: "the mirror's
 * thread has an open request"), on the owner's agents connection the page already holds. It isn't a
 * `bot_requests` row, so the bots API doesn't carry it; the agents snapshot does. `null` when the
 * thread asks nothing, or this viewer can't open the owner's agents.
 */
export function useThreadQuestion(owner: string, thread: string | null, waiting: boolean): ThreadQuestion | null {
  const [found, setFound] = useState<ThreadQuestion | null>(null);
  useEffect(() => {
    if (!thread || !waiting) return setFound(null);
    let gone = false;
    let undo: (() => void)[] = [];
    void import("./agents-client").then(({ clientFor }) => {
      if (gone) return;
      const c = clientFor(owner);
      let release: (() => void) | null = c.hold();
      const look = () => {
        // A viewer who can't open the owner's agents: let go (no question to show them here).
        if (release && refused(c)) {
          release();
          release = null;
        }
        let rec: { machine: string; value: Request } | null = null;
        for (const r of c.getSnapshot().data.requests.values()) if (r.value.thread === thread && r.value.status === "pending" && (!rec || r.value.created_at > rec.value.created_at)) rec = r;
        setFound((was) => {
          if (!rec) return null;
          if (was?.request === rec.value) return was;
          const machine = rec.machine;
          const id = rec.value.id;
          return { request: rec.value, respond: (response) => c.run(machine, { type: "request.respond", request: id, response }) };
        });
      };
      undo = [() => release?.(), c.subscribe(look)];
      look();
    });
    return () => {
      gone = true;
      undo.forEach((f) => f());
    };
  }, [owner, thread, waiting]);
  return found;
}
