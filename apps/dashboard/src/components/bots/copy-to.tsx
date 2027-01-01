import { Copy } from "lucide-react";
import { Portrait } from "@/components/repo/avatar";
import type { BotRow } from "@/lib/bots-api";
import { openTeammate } from "@/lib/bots-panel";
import { addTeamBot } from "@/lib/bots-team";
import { noticeFailed, showNotice } from "@/lib/notice";
import { managesOrg } from "@/lib/orgs-api";
import { useOrgs } from "@/lib/org-scope";
import { useViewer } from "@/lib/viewer";
import { MenuItem, MenuSub, MenuSubPopup, MenuSubTrigger } from "../agents/ui/menu";
import { confirmAction } from "../confirm-dialog";

/** In a bot's own menus, for who manages it: a copy in their personal space or another organisation they run (docs/code/bots.md §2.4). */
export function CopyTo({ bot: b }: { bot: BotRow }) {
  const viewer = useViewer();
  const { orgs } = useOrgs();
  const me = viewer.status === "signed_in" ? viewer.handle : null;
  const run = orgs.filter((o) => o.role && managesOrg(o.role));
  const places = [...(me ? [{ name: me, called: "Personal", org: false }] : []), ...run.map((o) => ({ name: o.name, called: o.display_name || o.name, org: true }))];
  const to = places.filter((p) => p.name !== b.owner);
  if (!to.length || to.length === places.length) return null;
  const copy = async (p: (typeof places)[number]) => {
    const there = p.org ? p.called : "your personal space";
    const sees = p.org ? ` ${p.called}'s people can work with it, and see what it remembers.` : "";
    if (!(await confirmAction(`Copy ${b.display_name} to ${there}? Its instructions, what it remembers and its routines go along, the routines turned off.${sees} It uses ${p.org ? `${p.called}'s` : "your own"} model access and repositories there. ${b.display_name} stays here, with its chats.`, { action: "Copy", danger: false }))) return;
    try {
      const { viewerBots } = await import("@/lib/bots-api");
      const made = await viewerBots.copy(b.owner, b.handle, p.name);
      addTeamBot(made);
      showNotice({ text: `${made.display_name} is in ${there} too`, action: { label: "Open", run: () => openTeammate({ kind: "bot", owner: made.owner, handle: made.handle }) } });
    } catch (e) {
      noticeFailed(`Couldn't copy ${b.display_name}`, e);
    }
  };
  return (
    <MenuSub>
      <MenuSubTrigger>
        <Copy className="size-3.5" />
        Copy to
      </MenuSubTrigger>
      <MenuSubPopup className="w-52">
        {to.map((p) => (
          <MenuItem key={p.name} onClick={() => void copy(p)}>
            <Portrait name={p.name} size={16} org={p.org} />
            <span className="truncate">{p.called}</span>
          </MenuItem>
        ))}
      </MenuSubPopup>
    </MenuSub>
  );
}
