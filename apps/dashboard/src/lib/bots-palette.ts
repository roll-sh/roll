/**
 * ⌘K's bots (docs/code/bots.md §10.2.13): the bots the viewer can ask, from their own and each of
 * their orgs', read when the palette opens; and the ask itself, which starts a chat turn with one
 * (the call the bot page's Chat tab makes) and says where its session is. The client loads with the
 * palette (`import()`), never with the shell.
 */

import { useEffect, useState } from "react";
import type { BotJump } from "./jump";
import { useOrgs } from "./org-scope";
import { useViewer } from "./viewer";

export type PaletteBots = { status: "loading" | "ready" | "absent"; bots: BotJump["bot"][] };

/** The viewer's bots, read once while `on` (the palette is open). Absent where this roll has no bots. */
export function usePaletteBots(on: boolean): PaletteBots {
  const viewer = useViewer();
  const { orgs, status: orgStatus } = useOrgs();
  const me = viewer.status === "signed_in" ? viewer.handle : null;
  const [s, setS] = useState<PaletteBots>({ status: "loading", bots: [] });
  const owners = [...(me ? [me] : []), ...orgs.map((o) => o.name)].join("\n");
  useEffect(() => {
    if (!on || !me || orgStatus === "loading") return;
    let live = true;
    void import("./bots-api").then(async ({ viewerBots }) => {
      const lists = await Promise.all(owners.split("\n").map((o) => viewerBots.bots(o).catch(() => [])));
      if (!live) return;
      if (lists.every((l) => l === null)) return setS({ status: "absent", bots: [] });
      const bots = lists.flatMap((l) => l ?? []).map((b) => ({ owner: b.owner, handle: b.handle, display_name: b.display_name, avatar: b.avatar, display: b.display, state: b.state, estop: b.estop }));
      setS({ status: "ready", bots });
    });
    return () => {
      live = false;
    };
  }, [on, me, owners, orgStatus]);
  return me ? s : { status: "absent", bots: [] };
}

/** Where a bot's session opens: `/app/bots/{owner}/{handle}/sessions/{id}`. */
export const sessionHref = (owner: string, handle: string, id: string) => `/app/bots/${encodeURIComponent(owner)}/${encodeURIComponent(handle)}/sessions/${encodeURIComponent(id)}`;

/** Ask a bot from ⌘K: a chat turn with `message`. Resolves to its session's page. */
export async function askBot(owner: string, handle: string, message: string): Promise<string> {
  const { viewerBots, newKey } = await import("./bots-api");
  const s = await viewerBots.startSession(owner, handle, { subject: { kind: "chat" }, message, key: newKey() });
  return sessionHref(owner, handle, s.id);
}
