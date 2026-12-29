import { useShownOwner } from "./agents/use-connection";
import { composeGoal } from "@/lib/agents-compose";
import { useLocation, useNavigate } from "@tanstack/react-router";
import { useMemo, useRef, useState, type RefObject } from "react";
import { useSession } from "@/lib/accounts-session";
import { showAgents } from "@/lib/agents-surface";
import { askBot, usePaletteBots } from "@/lib/bots-palette";
import { openTeammate, panelViewOf } from "@/lib/bots-panel";
import { useInbox } from "@/lib/bots-inbox";
import { botJumps, findJumps, jumpTargets, kindJumps, offeredJumps, orgJumps, deskJumps, type BotJump, type JumpAction } from "@/lib/jump";
import { useOffered, useOpened } from "@/lib/opened";
import { goDesk } from "@/lib/desk-switch";
import { deskName, onDesk, useDesk, useDesks } from "@/lib/desks";
import { useOrgs } from "@/lib/org-scope";
import { useKnownEnvs } from "@/lib/known-envs";
import { recentJumps, useRecentPlaces } from "@/lib/recent-places";
import type { ResourceKind } from "@/lib/workspace-api";
import { KIND_LABEL, type ResourceState } from "@/lib/workspace-resources";
import { useWorkspace } from "@/lib/workspace-store";
import { AskPanel, type AskTo } from "./ask";
import { goToOne } from "./ask-line";
import type { Typed } from "./palette";
import { BotAvatar } from "./bots/bot-avatar";
import { Face } from "./resource/face";
import { signOutHere } from "./sign-out-here";
import { openNewProject } from "./workspace/new-project-open";
import { useRunsRoll } from "@/lib/runs-roll";
import { openNewBot } from "./bots/new-bot-open";

const DOT: Record<ResourceState, string> = { online: "bg-ok", starting: "bg-accent", idle: "bg-subtle", off: "bg-subtle", closed: "bg-subtle", failed: "bg-danger", missing: "bg-danger" };

/**
 * ⌘K: go to a page, a project's page or a resource by name, or do one of the shell's actions
 * (lib/jump.ts), or ask roll. Bots are a group of it (docs/code/bots.md §10.2.13): `@` or a bot's
 * name lists the viewer's bots with their faces and states; picking one turns the line into an ask
 * to it, and Enter starts a chat with it and opens that chat in the teammate panel beside the page.
 */
export function PaletteAsk({ kind, onClose, typed, onHere }: { /** Opened with every one of these. */ kind?: ResourceKind; onClose: () => void; /** What the shell's field was given before this was here. */ typed?: RefObject<Typed>; onHere?: () => void }) {
  const ws = useWorkspace();
  const session = useSession();
  const runs = useRunsRoll();
  const navigate = useNavigate();
  const envs = useKnownEnvs();
  const bots = usePaletteBots(true);
  const inbox = useInbox(session.status === "signed_in");
  const waiting = inbox.items.length;
  const orgs = useOrgs();
  const desks = useDesks();
  const desk = useDesk();
  const page = useOpened();
  const offered = useOffered();
  // A roll without roll code has no agents: ⌘K only goes places there.
  const agents = !ws.off?.has("repo");
  const targets = useMemo(() => {
    const all = [...offered.flatMap(offeredJumps), ...jumpTargets(ws.projects, ws.inventory, ws.kinds, envs, agents, runs), ...orgJumps(orgs.orgs), ...deskJumps(desks.desks.map((d) => ({ id: d.id, name: deskName(d, orgs.orgs) })), desks.current)];
    return bots.status === "ready" ? [...all, ...botJumps(bots.bots, waiting)] : all;
  }, [offered, ws.projects, ws.inventory, ws.kinds, envs, agents, runs, bots, waiting, orgs.orgs, desks]);
  const [chosen, choose] = useState(kind);
  // Of the desk they're on, as Home counts them.
  const all = useMemo(() => (chosen ? kindJumps(chosen, ws.projects, onDesk(desk, ws.projects, ws.inventory, { orgs: orgs.orgs, status: orgs.status }).inventory) : []), [chosen, ws.projects, ws.inventory, desk, orgs.orgs, orgs.status]);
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
    "sign-out": () => void signOutHere("/signin"),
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
      typed={typed}
      onHere={onHere}
      settled={(q) => ws.status !== "loading" && !(q.trimStart().startsWith("@") && bots.status === "loading")}
      heading={offered[0]?.name}
      kept={
        chosen
          ? {
              ...goToOne(chosen),
              chip: (
                <>
                  <Face kind={chosen} size={16} />
                  <span className="font-medium">{KIND_LABEL[chosen]}</span>
                </>
              ),
              clear: () => choose(undefined),
              chosen: chosen !== kind,
            }
          : null
      }
      jumps={(q) => {
        query.current = q;
        if (chosen) return q.trim() ? findJumps(all, q, Infinity) : all;
        const to = addressed(q);
        if (to) return [to.jump];
        if (q.trim()) return findJumps(targets, q);
        // The first ones stand under their own name.
        const now = offered.flatMap((o, i) => offeredJumps(o).map((j) => (i ? j : { ...j, hint: "" })));
        return page ? now : [...now, ...recentJumps(targets, places, here)];
      }}
      onEscape={onClose}
      // A question goes to the agents as a goal in the prompt bar, where the project and the model show before anything starts.
      onAsk={
        agents
          ? (goal) => {
              onClose();
              if (!owner) return showAgents({ kind: "new" });
              composeGoal(owner, goal);
              showAgents({ kind: "canvas" });
            }
          : null
      }
      icon={(j) => ("bot" in j ? <BotAvatar owner={j.bot.owner} handle={j.bot.handle} avatar={j.bot.avatar} size={16} state={j.bot.display === "done" ? undefined : j.bot.display} asleep={j.bot.estop || j.bot.state !== "active"} /> : "state" in j && j.state ? <i className={`size-1.5 rounded-full ${DOT[j.state]}`} /> : null)}
      to={to}
      onJump={(j) => {
        if ("bot" in j) {
          setDraft(addressed(query.current)?.words ?? "");
          return setAsking(j.bot);
        }
        if ("kind" in j) return choose(j.kind);
        onClose();
        if ("run" in j) return j.run();
        if ("desk" in j) return goDesk(j.desk);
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
