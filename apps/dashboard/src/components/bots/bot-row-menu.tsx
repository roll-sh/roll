import { ArrowUpToLine, Eraser, ListRestart, MessageCircle, Pause, Play, UserRound } from "lucide-react";
import { useState } from "react";
import { Menu, MenuItem, MenuPopup, MenuSeparator } from "@/components/agents/ui/menu";
import { useOpening } from "@/components/agents/ui/opening";
import { openTeammate } from "@/lib/bots-panel";
import { chatChanged, putTeamBot, type TeamRow } from "@/lib/bots-team";
import { scopeOfName } from "@/lib/desks";
import { useOrgs } from "@/lib/org-scope";
import { useViewer } from "@/lib/viewer";
import { noticeFailed } from "@/lib/notice";
import { OnDesks } from "../desks/on-desks";
import { CopyTo } from "./copy-to";

/** A row's menu (a right-click, or its "…"): Open, Profile, the spaces it's in, Start fresh, its place in the list, Pause or Resume. */
export function RowMenu({ row: r, at, onTop, onReset, onClose }: { row: TeamRow; at: Element | { x: number; y: number } | null; onTop?: () => void; onReset?: () => void; onClose: () => void }) {
  const b = r.bot;
  const viewer = useViewer();
  const { orgs } = useOrgs();
  const me = viewer.status === "signed_in" ? viewer.handle : null;
  const [anchor] = useState(at);
  const point = anchor && !(anchor instanceof Element) ? anchor : null;
  const view = (pane?: "profile") => openTeammate({ kind: "bot", owner: b.owner, handle: b.handle, ...(pane ? { pane } : {}) });
  // Its person, or whoever made it, may pause it (an org's admins too: the server says no to anyone else).
  const pauses = !b.estop && b.state !== "stopped" && !!me && (b.owner_user === me || b.created_by === me || b.owner === me);
  const act = async (f: (api: typeof import("@/lib/bots-api").viewerBots) => Promise<unknown>) => {
    const { viewerBots } = await import("@/lib/bots-api");
    return f(viewerBots);
  };
  return (
    <Menu {...useOpening(onClose)}>
      <MenuPopup
        aria-label={`${b.display_name}'s actions`}
        anchor={point ? { getBoundingClientRect: () => DOMRect.fromRect({ x: point.x, y: point.y, width: 0, height: 0 }) } : ((anchor as Element | null) ?? undefined)}
        align={point ? "start" : "end"}
        sideOffset={point ? 2 : 4}
        className="w-52"
      >
        <MenuItem onClick={() => view()}>
          <MessageCircle className="size-3.5" />
          Open
        </MenuItem>
        <MenuItem onClick={() => view("profile")}>
          <UserRound className="size-3.5" />
          Profile
        </MenuItem>
        <OnDesks kind="bots" id={b.id} scope={scopeOfName(b.owner, orgs)} />
        <MenuItem
          disabled={!r.chat}
          onClick={() =>
            void act(async (api) => {
              await api.freshChat(b.owner, b.handle);
              chatChanged(b.id);
            }).catch((e) => noticeFailed(`Couldn't start fresh with ${b.display_name}`, e))
          }
        >
          <Eraser className="size-3.5" />
          Start fresh
        </MenuItem>
        {onTop && (
          <MenuItem onClick={onTop}>
            <ArrowUpToLine className="size-3.5" />
            Move to top
          </MenuItem>
        )}
        {onReset && (
          <MenuItem onClick={onReset}>
            <ListRestart className="size-3.5" />
            Back to roll&apos;s order
          </MenuItem>
        )}
        <CopyTo bot={b} />
        {pauses && (
          <>
            <MenuSeparator />
            <MenuItem onClick={() => void act(async (api) => putTeamBot(await (b.state === "active" ? api.pause(b.owner, b.handle) : api.resume(b.owner, b.handle)))).catch((e) => noticeFailed(`Couldn't ${b.state === "active" ? "pause" : "resume"} ${b.display_name}`, e))}>
              {b.state === "active" ? <Pause className="size-3.5" /> : <Play className="size-3.5" />}
              {b.state === "active" ? "Pause" : "Resume"}
            </MenuItem>
          </>
        )}
      </MenuPopup>
    </Menu>
  );
}

