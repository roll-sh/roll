import { MessageCircle } from "lucide-react";
import { useMemo } from "react";
import { Link } from "@/components/link";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { BotChip } from "@/components/bots/bot-chip";
import type { AgentsData } from "@/lib/agents-store";
import type { SandboxBots } from "@/lib/agents-views";
import { activeTurn, stateWord } from "@/lib/bot-state";
import { useInbox } from "@/lib/bots-inbox";
import { botAppHref } from "@/lib/bots-panel";
import { teamRow, useTeam, type TeamRow } from "@/lib/bots-team";
import { useBotColor } from "@/lib/bot-color";
import { tint } from "./identity";

/** A resolved home survives renames. Several bots can share a sandbox or follow its role. */
export function useSandboxBots(owner: string | null, machines: AgentsData["machines"], standalone: boolean): SandboxBots {
  const team = useTeam();
  const inbox = useInbox(standalone && !!owner && team.status === "ready");
  return useMemo(() => {
    const homes = new Map<string, TeamRow[]>();
    if (!owner || team.status !== "ready") return homes;
    const now = Math.floor(Date.now() / 1000);
    const me = inbox.status === "ready" ? team.owners[0] : null;
    for (const bot of team.bots) {
      const id = bot.home.id;
      if (!id || bot.owner.toLowerCase() !== owner.toLowerCase() || !machines.get(id)?.value.sandbox) continue;
      const rows = homes.get(id) ?? [];
      rows.push(teamRow(bot, team.sessions[bot.id] ?? [], inbox.items, now, false, me));
      homes.set(id, rows);
    }
    return homes;
  }, [owner, machines, team, inbox]);
}

/** Never echo a question, plan, command or chat preview on the canvas. */
function status(row: TeamRow, asleep: boolean): string {
  if (row.kind === "off") return row.bot.state === "paused" && !row.bot.estop ? "Paused" : "Stopped";
  if (row.kind === "held" && row.state === "needs_you") return "Waiting for a reply";
  if (row.state) return stateWord(row.state, row.session ? activeTurn(row.session.turns) : null);
  return asleep ? "Wakes when you ask" : "Idle";
}

/** The same face and live activity as the roster. The link opens the viewer's own chat. */
export function SandboxBot({ row, asleep }: { row: TeamRow; asleep: boolean }) {
  const { bot } = row;
  const color = useBotColor(bot.owner, bot.handle, bot.avatar);
  const name = bot.display_name || bot.handle;
  return (
    <div data-head style={tint(`bot:${color}`)} className="flex min-w-0 items-center gap-2.5 border-b border-line bg-(--tint)/[0.06] px-3 py-3 first-of-type:rounded-t-[11px]">
      <span data-identity="bot">
        <BotAvatar owner={bot.owner} handle={bot.handle} avatar={bot.avatar} size={38} state={row.state} activity={row.activity} asleep={row.asleep || (asleep && !row.state)} />
      </span>
      <div className="min-w-0 flex-1">
        <div data-title className="flex items-center gap-1.5">
          <span className="truncate text-[14px] font-semibold tracking-[-0.015em]" title={`${name} (@${bot.handle})`}>{name}</span>
          <BotChip />
        </div>
        <p data-line className={`mt-0.5 truncate text-[12px] ${row.tone === "danger" ? "text-danger" : row.tone === "accent" ? "text-accent" : "text-muted"}`}>{status(row, asleep)}</p>
      </div>
      <Link
        data-bot-chat
        data-nodrag
        draggable={false}
        href={botAppHref(bot.owner, bot.handle)}
        aria-label={`Chat with ${name}`}
        className="inline-flex h-8 shrink-0 items-center gap-1.5 rounded-lg border border-line-2 bg-panel px-2.5 text-[12.5px] font-medium transition-colors hover:border-line-3 hover:bg-panel-2 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent"
      >
        <MessageCircle aria-hidden className="size-3.5" strokeWidth={1.5} />
        Chat
      </Link>
    </div>
  );
}
