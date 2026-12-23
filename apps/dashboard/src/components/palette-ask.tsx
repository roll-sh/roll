import { useShownOwner } from "./agents/use-connection";
import { composeGoal } from "@/lib/agents-compose";
import { useLocation, useNavigate } from "@tanstack/react-router";
import { useMemo, useRef, useState } from "react";
import { useSession } from "@/lib/accounts-session";
import { showAgents } from "@/lib/agents-surface";
import { askBot, usePaletteBots } from "@/lib/bots-palette";
import { openTeammate, panelViewOf } from "@/lib/bots-panel";
import { useInbox } from "@/lib/bots-inbox";
import { botJumps, findJumps, jumpTargets, orgJumps, type BotJump, type JumpAction } from "@/lib/jump";
import { setScope, useOrgs } from "@/lib/org-scope";
import { useKnownEnvs } from "@/lib/known-envs";
import { recentJumps, useRecentPlaces } from "@/lib/recent-places";
import { useWorkspace } from "@/lib/workspace-store";
import { AskPanel, type AskTo } from "./ask";
import { BotAvatar } from "./bots/bot-avatar";
import { signOutHere } from "./workspace/account";
import { openNewProject } from "./workspace/new-project-open";
import { openNewBot } from "./bots/new-bot-open";

/**
 * ⌘K: go to a page, a project's page or a resource by name, or do one of the shell's actions
 * (lib/jump.ts), or ask roll. Bots are a group of it (docs/code/bots.md §10.2.13): `@` or a bot's
 * name lists the viewer's bots with their faces and states; picking one turns the line into an ask
 * to it, and Enter starts a chat with it and opens that chat in the teammate panel beside the page.
 */
export function PaletteAsk({ onClose }: { onClose: () => void }) {
  const ws = useWorkspace();
  const session = useSession();
  const navigate = useNavigate();
  const envs = useKnownEnvs();
  const bots = usePaletteBots(true);
  const inbox = useInbox(session.status === "signed_in");
  const waiting = inbox.items.length;
  const orgs = useOrgs();
  const targets = useMemo(() => {
    const all = [...jumpTargets(ws.projects, ws.inventory, ws.kinds, envs), ...orgJumps(orgs.orgs, orgs.scope)];
    return bots.status === "ready" ? [...all, ...botJumps(bots.bots, waiting)] : all;
  }, [ws.projects, ws.inventory, ws.kinds, envs, bots, waiting, orgs.orgs, orgs.scope]);
  const places = useRecentPlaces();
  const here = useLocation({ select: (l) => l.pathname + (l.searchStr ?? "") });
  const owner = useShownOwner()?.owner ?? null;
  const [asking, setAsking] = useState<BotJump["bot"] | null>(null);
  // "@rev which one is right?": the bot named, then the words for it, carried into its ask line.
  const query = useRef("");
  const [draft, setDraft] = useState("");
  const addressed = (q: string) => {
    const m = /^@([\w.-]+)\s+(\S[\s\S]*)$/.exec(q.trimStart());
    if (!m) return null;
    const named = targets.filter((j): j is BotJump => "bot" in j && j.bot.handle.toLowerCase() === m[1].toLowerCase());
    return named.length === 1 ? { jump: named[0], words: m[2] } : null;
  };
  const act: Record<JumpAction, () => void> = {
    "new-project": openNewProject,
    "new-bot": () => openNewBot(),
    "agent-settings": () => showAgents({ kind: "settings", target: "owner" }),
    "sign-out": () => void signOutHere(session.status === "signed_in").then(() => navigate({ href: "/signin" })),
  };
  const to: AskTo | null = asking
    ? {
        name: `@${asking.handle}`,
        chip: (
          <>
            <BotAvatar owner={asking.owner} handle={asking.handle} avatar={asking.avatar} size={18} state={asking.display} />
            <span className="font-medium">@{asking.handle}</span>
          </>
        ),
        // The chat opens in the teammate panel beside the page: asking never leaves it.
        send: async (text) => {
          await askBot(asking.owner, asking.handle, text);
          onClose();
          openTeammate({ kind: "bot", owner: asking.owner, handle: asking.handle });
        },
        clear: () => (setAsking(null), setDraft("")),
        draft,
      }
    : null;
  return (
    <AskPanel
      autoFocus
      jumps={(q) => {
        query.current = q;
        const to = addressed(q);
        if (to) return [to.jump];
        return q.trim() ? findJumps(targets, q) : recentJumps(targets, places, here);
      }}
      onEscape={onClose}
      // A question goes to the agents as a goal in the prompt bar, where the project and the model show before anything starts.
      onAsk={(goal) => {
        onClose();
        if (!owner) return showAgents({ kind: "new" });
        composeGoal(owner, goal);
        showAgents({ kind: "canvas" });
      }}
      icon={(j) => ("bot" in j ? <BotAvatar owner={j.bot.owner} handle={j.bot.handle} avatar={j.bot.avatar} size={16} state={j.bot.display === "done" ? undefined : j.bot.display} asleep={j.bot.estop || j.bot.state !== "active"} /> : null)}
      to={to}
      onJump={(j) => {
        if ("bot" in j) {
          setDraft(addressed(query.current)?.words ?? "");
          return setAsking(j.bot);
        }
        onClose();
        if ("scope" in j) return setScope(j.scope);
        // Needs you (and anything else the teammate panel shows) opens beside the page.
        const panel = "href" in j ? panelViewOf(j.href) : null;
        if (panel) openTeammate(panel);
        else if ("href" in j && j.href === "/dashboard/agents") showAgents({ kind: "canvas" });
        else if ("href" in j) void navigate({ href: j.href });
        else act[j.action]();
      }}
    />
  );
}
