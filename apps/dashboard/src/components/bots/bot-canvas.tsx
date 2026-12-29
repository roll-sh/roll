import { useNavigate } from "@tanstack/react-router";
import { ArrowLeft, CircleDot, GitPullRequest, MessageSquare } from "lucide-react";
import { useCallback, useMemo, useRef } from "react";
import { Card, THREAD_H, ThreadCard, useThreadFacts } from "@/components/agents/nodes";
import { AgentsCanvas } from "@/components/agents/agents-canvas";
import { Conversation, IconButton } from "@/components/agents/session";
import { AgentsContext, useAgentsSnapshot, useHold, type AgentsCtx } from "@/components/agents/use-agents";
import { useAgentsConnection } from "@/components/agents/use-connection";
import { saidFrom } from "@/lib/here";
import { sameGraph, type Graph, type GraphNode } from "@/lib/agents-graph";
import type { Size } from "@/lib/agents-layout";
import { emptyData } from "@/lib/agents-store";
import { botCanvas } from "@/lib/bot-canvas";
import { botColor } from "@/lib/bot-color";
import { planOf, planProgress, stepLine, turnGoing } from "@/lib/bot-state";
import type { BotRow, Chat, LiveAgent, SessionView } from "@/lib/bots-api";
import { botAppHref } from "@/lib/bots-panel";
import { useRosterRows } from "@/lib/bots-roster";
import { teamRow, useTeam, type TeamRow } from "@/lib/bots-team";
import { AgentGlyph, agentWord } from "./chat-together";
import { RosterHead } from "./sidebar-bots";

const NO_DATA = emptyData();
const BOT_W = 248;
const WORK_W = 272;
const AGENT_W = 296;

/**
 * The other half of a bot's full page (docs/code/bots.md §10.2): the agents' canvas, holding this
 * bot alone. The bot, what it's on with its plan, and every agent it started, live; a lead's team
 * stands beside its own work, each with theirs. An agent's card opens its conversation here, in
 * the canvas's place, and a teammate's opens that bot's page.
 */
export function BotCanvas({ bot: b, chat, open, onOpen }: { bot: BotRow; chat: Chat | null; /** The agent whose conversation is open here. */ open: string | null; onOpen: (thread: string | null) => void }) {
  const navigate = useNavigate();
  const { sessions } = useTeam();
  const bots = useRosterRows();
  const row = bots.find((r) => r.bot.id === b.id) ?? teamRow(b, sessions[b.id] ?? [], [], Math.floor(Date.now() / 1000));
  const team = bots.filter((r) => r.bot.owner === b.owner && r.bot.reports_to === b.handle);
  // The agents' own records, from the owner's mirror: what each does right now, its model, its changes.
  const conn = useAgentsConnection({ owner: b.owner });
  useHold(conn.client);
  const data = useAgentsSnapshot(conn.client)?.data ?? NO_DATA;
  const facts = useThreadFacts(data);

  const next = botCanvas(row, chat, team, sessions, (r) => `--bot-${botColor(r.bot.owner, r.bot.handle, r.bot.avatar)}`);
  // A step or a word changes a card, not the graph: the layout keeps still for it.
  const kept = useRef<Graph | null>(null);
  const graph = (kept.current = sameGraph(kept.current, next.graph));

  const openThread = useCallback((thread: string) => onOpen(thread), [onOpen]);
  const close = useCallback(() => onOpen(null), [onOpen]);
  const ctx = useMemo<AgentsCtx | null>(
    () => (conn.client ? { client: conn.client, owner: b.owner, demo: false, openThread, close, focus: close, services: conn.services ?? undefined } : null),
    [conn.client, conn.services, b.owner, openThread, close],
  );

  const render = (n: GraphNode) => {
    const c = next.cards.get(n.key);
    if (!c) return null;
    if (c.kind === "bot") return <BotNode row={c.row} onOpen={c.root ? undefined : () => void navigate({ href: botAppHref(c.row.bot.owner, c.row.bot.handle) })} />;
    if (c.kind === "work") return <WorkNode session={c.session} />;
    const t = ctx && data.threads.get(c.agent.thread);
    if (!t) return <AgentNode agent={c.agent} />;
    return <ThreadCard thread={t.value} machine={data.machines.get(t.machine)?.value} {...facts(t.value)} />;
  };
  const size = useCallback((n: GraphNode): Size => (n.kind === "machine" ? { w: BOT_W, h: 64 } : n.kind === "project" ? { w: WORK_W, h: 96 } : { w: AGENT_W, h: THREAD_H }), []);

  const thread = open ? data.threads.get(open) : undefined;
  const canvas = (
    <AgentsCanvas
      graph={graph}
      storageKey={`bot:${b.id}`}
      fitKey={[...graph.nodes.keys()].join()}
      render={render}
      defaultSize={size}
      active={!thread}
      overlay={
        graph.nodes.size === 1 && (
          <p className="fade-in pointer-events-none absolute inset-x-6 bottom-16 text-center text-[12.5px] text-pretty text-subtle">
            {row.kind === "working" ? `${b.display_name} is on it.` : `Ask ${b.display_name} for something.`} The agents it starts show up here as they work.
          </p>
        )
      }
    />
  );
  if (!ctx) return canvas;
  return (
    <AgentsContext.Provider value={ctx}>
      {thread ? (
        <div className="fade-in absolute inset-0 flex flex-col bg-sheet">
          <Conversation
            thread={thread.value}
            machine={data.machines.get(thread.machine)?.value}
            start={
              <IconButton label={`Back to ${b.display_name}'s canvas`} onClick={close}>
                <ArrowLeft className="size-4" />
              </IconButton>
            }
          />
        </div>
      ) : (
        canvas
      )}
    </AgentsContext.Provider>
  );
}

/** A bot on the canvas: its living face, its name, and what it's doing or what it's for. */
function BotNode({ row: r, onOpen }: { row: TeamRow; onOpen?: () => void }) {
  const b = r.bot;
  const doing = r.kind === "working" || r.kind === "asks";
  return (
    <Card width={BOT_W} tint={`bot:${botColor(b.owner, b.handle, b.avatar)}`} tone={r.kind === "working" ? "busy" : r.kind === "asks" ? "waiting" : undefined} onClick={onOpen} label={b.display_name}>
      <div data-head className="flex items-center gap-3 rounded-[11px] bg-(--tint)/[0.06] px-3 py-2.5">
        <RosterHead row={r} size={38} />
        <div className="min-w-0 flex-1">
          <p data-title className="truncate text-[14px] font-semibold tracking-[-0.02em]">{b.display_name}</p>
          <p className={`truncate text-[12px] ${r.kind === "asks" ? "text-accent" : "text-muted"}`}>
            {doing && r.line ? (
              <span className={r.kind === "working" ? "shimmer" : ""}>
                {r.line}
                {r.arg && ` ${r.arg}`}
              </span>
            ) : r.kind === "off" ? (
              "Paused"
            ) : (
              b.role || "Free"
            )}
          </p>
        </div>
      </div>
    </Card>
  );
}

/** Plan items shown at once: around the one it's on. */
const PLAN = 5;

/** One thing a bot is on: what the viewer asked in their chat (its steps and plan are beside it there), or a pull request or an issue with the step it's at and its plan. */
function WorkNode({ session: s }: { session: SessionView | Chat }) {
  const going = s.turns.some(turnGoing);
  const plan = planOf(s);
  const p = planProgress(plan);
  const from = Math.max(0, Math.min((p.current ?? p.done) - 1, plan.length - PLAN));
  const step = going && s.live?.step ? stepLine(s.live.step) : null;
  const chat = s.subject.kind === "chat";
  const Icon = chat ? MessageSquare : s.subject.kind === "change" ? GitPullRequest : CircleDot;
  const asked = s.turns.findLast((t) => !t.relayed_by && (t.origin === "chat" || t.origin === "palette"))?.message;
  const title = chat ? (asked && saidFrom(asked).text.trim()) || "Your chat" : s.subject.title.trim() || "Untitled";
  return (
    <Card width={WORK_W} tone={going ? "busy" : undefined} label={title}>
      <div className="px-3.5 py-3">
        <div className="flex items-start gap-2">
          <Icon aria-hidden className="mt-[3px] size-3.5 shrink-0 text-muted" />
          <p data-title className="line-clamp-2 min-w-0 flex-1 leading-snug font-medium tracking-[-0.01em]">{title}</p>
          {going && p.total > 0 && (
            <span className="shrink-0 font-mono text-[11px] leading-5 text-subtle tabular-nums" aria-label={`${p.done} of ${p.total} done`}>
              {p.done}/{p.total}
            </span>
          )}
        </div>
        {!chat && s.subject.repo && (
          <p className="mt-0.5 truncate pl-[22px] font-mono text-[11px] text-subtle">
            {s.subject.repo}
            {s.subject.number !== null && `#${s.subject.number}`}
          </p>
        )}
        {!chat && going && (
          <p className="mt-1 truncate pl-[22px] text-[12px]">
            <span className="shimmer">{step ? `${step.verb} ${step.arg}`.trim() : "Thinking"}</span>
          </p>
        )}
        {!chat && going && plan.length > 0 && (
          <ol data-detail className="mt-2.5 space-y-1 border-t border-line pt-2.5">
            {plan.slice(from, from + PLAN).map((it, i) => (
              <li key={from + i} className={`flex items-baseline gap-2 text-[12px] ${it.status === "in_progress" ? "text-fg" : it.status === "pending" ? "text-muted" : "text-subtle line-through decoration-line-3"}`}>
                <span aria-hidden className={`block size-1.5 shrink-0 -translate-y-px rounded-full ${it.status === "in_progress" ? "bg-accent" : it.status === "pending" ? "border border-line-3" : "bg-line-3"}`} />
                <span className="min-w-0 truncate">{it.text}</span>
              </li>
            ))}
          </ol>
        )}
      </div>
    </Card>
  );
}

/** An agent whose own record isn't here (its machine is gone, or it isn't the viewer's to read): what the bot said of it. */
function AgentNode({ agent: a }: { agent: LiveAgent }) {
  return (
    <Card width={AGENT_W} tone={a.state === "running" ? "busy" : a.state === "waiting" ? "waiting" : a.state === "failed" ? "error" : undefined} label={a.title || "An agent"}>
      <div className="flex items-center gap-2.5 px-3.5 py-3">
        <span className="grid size-3.5 shrink-0 place-items-center">
          <AgentGlyph state={a.state} />
        </span>
        <span data-title className="min-w-0 flex-1 truncate font-medium">{a.title || "An agent"}</span>
        <span className="shrink-0 text-[11px] text-subtle">{agentWord(a.state)}</span>
      </div>
    </Card>
  );
}
