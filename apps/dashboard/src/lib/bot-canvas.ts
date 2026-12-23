import type { Graph, GraphKind, GraphNode } from "./agents-graph";
import { turnGoing } from "./bot-state";
import type { Chat, LiveAgent, SessionView } from "./bots-api";
import type { TeamRow } from "./bots-team";

/** What a card on a bot's canvas stands for: a bot, one thing it's on, or an agent it started. */
export type BotCard = { kind: "bot"; row: TeamRow; root: boolean } | { kind: "work"; session: SessionView | Chat } | { kind: "agent"; agent: LiveAgent };

export interface BotCanvas {
  graph: Graph;
  cards: ReadonlyMap<string, BotCard>;
}

/** Agents that are over, shown at most: the newest. Every one still going shows. */
const OVER = 8;
const going = (a: LiveAgent) => a.state === "running" || a.state === "waiting";

/** The agents of a session: the running turn's, then its earlier turns', newest first, back to where the viewer last started fresh. */
export function agentsOf(s: SessionView | Chat): LiveAgent[] {
  const from = "fresh" in s ? Math.max(-1, ...s.fresh.map((f) => f.after)) : -1;
  const all = [...(s.live?.agents ?? []), ...s.turns.filter((t) => t.seq > from).toReversed().flatMap((t) => t.agents)];
  const seen = new Set<string>();
  const each = all.filter((a) => !seen.has(a.thread) && !!seen.add(a.thread));
  const over = each.filter((a) => !going(a)).slice(0, OVER);
  return each.filter((a) => going(a) || over.includes(a));
}

/**
 * A bot's work as a graph the agents' canvas draws: the bot, what it's on (the viewer's chat, a pull
 * request, an issue) with the agents each started, and a lead's team with what they're on. It uses
 * the agents graph's own kinds for their layout: a bot's children are lanes (`machine`), a piece of
 * work's agents a grid (`project`).
 */
export function botCanvas(root: TeamRow, chat: Chat | null, team: readonly TeamRow[], sessions: Readonly<Record<string, readonly SessionView[]>>, tint: (r: TeamRow) => string): BotCanvas {
  const nodes = new Map<string, GraphNode>();
  const cards = new Map<string, BotCard>();
  const add = (key: string, kind: GraphKind, id: string, parent: string | null, busy: boolean, color: string, card: BotCard) => {
    if (nodes.has(key)) return;
    nodes.set(key, { key, kind, id, machine: "", parent, children: [], busy, relation: null, tint: color });
    cards.set(key, card);
    if (parent) nodes.get(parent)!.children.push(key);
  };
  const addBot = (r: TeamRow, parent: string | null) => {
    const key = `b:${r.bot.id}`;
    const color = tint(r);
    add(key, "machine", r.bot.id, parent, r.kind === "working", color, { kind: "bot", row: r, root: !parent });
    const mine = sessions[r.bot.id] ?? [];
    // The viewer's chat with this page's bot is read whole, its past turns too; it shows while there's something in it.
    const talk = parent ? null : chat;
    const works = [...(talk && (talk.turns.some(turnGoing) || agentsOf(talk).length) ? [talk] : []), ...mine.filter((s) => !talk || s.subject.kind !== "chat")];
    for (const s of works) {
      const w = `w:${s.id}`;
      add(w, "project", s.id ?? key, key, s.turns.some(turnGoing), color, { kind: "work", session: s });
      for (const a of agentsOf(s)) add(`t:${a.thread}`, "thread", a.thread, w, a.state === "running", color, { kind: "agent", agent: a });
    }
  };
  addBot(root, null);
  for (const r of team) if (r.bot.id !== root.bot.id) addBot(r, `b:${root.bot.id}`);
  const edges = [...nodes.values()].flatMap((n) => (n.parent ? [{ from: n.parent, to: n.key, busy: n.busy, dashed: false, tint: n.tint }] : []));
  return { graph: { roots: [`b:${root.bot.id}`], nodes, edges }, cards };
}
