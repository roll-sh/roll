import { Bot as BotIcon, Box, CalendarClock, Check, ChevronDown, FolderGit2, GitBranchPlus, Palette, Pause, Pencil, Play, ShieldAlert, Square, Target, UserRound, Workflow, X } from "lucide-react";
import { createContext, useContext, useState, type ReactNode } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { Link } from "@/components/link";
import { madeLine, type MadeLine } from "@/lib/bot-platform";
import { ImportProgress } from "./import-progress";
import { showAgents } from "@/lib/agents-surface";
import { ApiError } from "@/lib/code-call";
import { viewerBots, type BotAction, type Exchange, type LiveAgent } from "@/lib/bots-api";
import { botAppHref, openTeammate, turnHref } from "@/lib/bots-panel";
import { useTeam } from "@/lib/bots-team";
import { exchangeEnd, exchangeGoing, exchangeVerb, issueRefs, progressOf } from "@/lib/bot-together";
import { useCardLink } from "@/lib/workspace-cards";
import { errorText } from "@/lib/error-text";
import { BotAvatar } from "./bot-avatar";
import { Busy } from "./session-parts";
import { TeammateHead } from "./teammate-head";

export { TeammateHead };

/**
 * The lines of a conversation where bots work together (docs/code/bots.md §4.4, §5.10–§5.13): who
 * started a turn when it wasn't the person, what a turn sent other bots and what came back, its
 * receipts with Undo, the agents it ran, and roll's lines about a manager's goal. Each is quiet
 * (roll's own voice, small heads, hairlines); only what's still going moves.
 */


/** A bot's name that opens the viewer's chat with it (at `turn`, when there is one). */
function BotName({ owner, handle, turn, className = "" }: { owner: string; handle: string; turn?: string | null; className?: string }) {
  return (
    <Link href={turn ? turnHref(owner, handle, turn) : botAppHref(owner, handle)} className={`font-medium text-fg/90 underline-offset-2 transition-colors hover:text-fg hover:underline ${className}`}>
      @{handle}
    </Link>
  );
}

/** A turn another bot started: "@rev asked", with its head, and what it said (its words, not the person's). */
export function FromBot({ owner, from, message }: { owner: string; from: string; message: string }) {
  return (
    <div className="bot-arrive max-w-[88%] space-y-1.5" role="group" aria-label={`@${from} asked`}>
      <p className="flex items-center gap-1.5 text-[12px] text-muted">
        <TeammateHead owner={owner} handle={from} size={16} />
        <BotName owner={owner} handle={from} />
        <span>asked</span>
      </p>
      <p className="rounded-2xl rounded-tl-md border border-line bg-fg/[0.025] px-3.5 py-2 text-[13.5px] leading-relaxed whitespace-pre-wrap text-fg/90">{message}</p>
    </div>
  );
}

/** The answers to what it sent, coming back: roll's quiet line naming who answered. */
export function AnswersBack({ owner, from }: { owner: string; from: string[] }) {
  return (
    <p className="bot-arrive flex items-center justify-center gap-1.5 text-center text-[11.5px] text-subtle">
      <span className="flex -space-x-1">
        {from.slice(0, 3).map((h) => (
          <TeammateHead key={h} owner={owner} handle={h} size={16} />
        ))}
      </span>
      {from.length ? (
        <span>
          {from.map((h, i) => (
            <span key={h}>
              {i > 0 && (i === from.length - 1 ? " and " : ", ")}
              <BotName owner={owner} handle={h} className="!font-normal text-muted" />
            </span>
          ))}{" "}
          answered
        </span>
      ) : (
        <span>Its teammates answered</span>
      )}
    </p>
  );
}

/**
 * What a turn sent other bots, where it asked: "Asked @fixer · is the retry fix in?", the other
 * bot's head moving while it works on it, then its answer folded under it (the first lines; all of
 * it on a click), or how it ended when it didn't answer. Its name opens the viewer's chat with it
 * at the turn that answered.
 */
export function Exchanges({ list }: { list: Exchange[] }) {
  if (!list.length) return null;
  return (
    <ul className="space-y-1.5">
      {list.map((x) => (
        <ExchangeLine key={x.id} x={x} />
      ))}
    </ul>
  );
}

function ExchangeLine({ x }: { x: Exchange }) {
  const [open, setOpen] = useState(false);
  const going = exchangeGoing(x);
  const end = exchangeEnd(x);
  const reply = x.reply?.trim() ?? "";
  const long = reply.split("\n").length > 3 || reply.length > 240;
  return (
    <li className="bot-arrive rounded-xl border border-line px-3 py-2">
      <div className="flex min-w-0 items-center gap-2 text-[12.5px]">
        <TeammateHead owner={x.owner} handle={x.bot} going={going} />
        <span className="shrink-0 text-muted">{exchangeVerb(x.mode)}</span>
        <BotName owner={x.owner} handle={x.bot} turn={x.turn} className="shrink-0" />
        <button type="button" onClick={() => setOpen((o) => !o)} aria-expanded={open} title={x.message} className="min-w-0 flex-1 truncate text-left text-subtle outline-none hover:text-muted focus-visible:text-fg">
          {x.message.split("\n")[0]}
        </button>
        <span className="shrink-0 text-[11.5px]">{going ? <Busy on>{x.state === "running" ? "Working on it" : "Sent"}</Busy> : end ? <span className="text-subtle">{end}</span> : null}</span>
      </div>
      {open && <p className="fade-in mt-1.5 text-[12.5px] leading-relaxed whitespace-pre-wrap text-muted">{x.message}</p>}
      {reply && !going && (
        <div className="mt-2 border-l border-line-2 pl-3">
          <p className={`text-[13px] leading-relaxed whitespace-pre-wrap ${end ? "text-muted" : "text-fg/85"} ${long && !open ? "line-clamp-3" : ""}`}>{reply}</p>
          {long && (
            <button type="button" onClick={() => setOpen((o) => !o)} className="mt-1 inline-flex items-center gap-1 text-[11.5px] text-subtle transition-colors hover:text-fg">
              <ChevronDown aria-hidden className={`size-3.5 transition-transform duration-200 motion-reduce:transition-none ${open ? "rotate-180" : ""}`} />
              {open ? "Less" : "All of it"}
            </button>
          )}
        </div>
      )}
    </li>
  );
}

const ACTION_ICON: Record<BotAction["kind"], typeof BotIcon> = {
  "bot.created": BotIcon,
  "self.updated": Palette,
  "bot.updated": Pencil,
  "bot.paused": Pause,
  "bot.resumed": Play,
  "routine.created": CalendarClock,
  "routine.updated": CalendarClock,
  "routine.removed": CalendarClock,
  "resource.created": Box,
  "repo.created": FolderGit2,
  "repo.imported": GitBranchPlus,
  "profile.saved": UserRound,
  "profile.forgotten": UserRound,
  "turn.lowered": ShieldAlert,
  "steer.held": ShieldAlert,
  "home.moved": Box,
  "fresh.needed": ShieldAlert,
};

/**
 * What a turn changed of bots and routines, as receipts where it happened: roll's line ("Made
 * @docwriter"), a made bot's head (it opens it), and Undo while the server says it can be undone,
 * "Undone" after. A second undo (someone was first) just reads the chat again.
 */
export function Receipts({ owner, handle, actions, onChanged }: { owner: string; handle: string; actions: BotAction[]; onChanged?: () => void }) {
  if (!actions.length) return null;
  return (
    <ul className="space-y-1" aria-label="What it changed">
      {actions.map((a) => (
        <Receipt key={a.id} owner={owner} handle={handle} a={a} onChanged={onChanged} />
      ))}
    </ul>
  );
}

function Receipt({ owner, handle, a, onChanged }: { owner: string; handle: string; a: BotAction; onChanged?: () => void }) {
  const team = useTeam();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [undone, setUndone] = useState<number | null>(a.undone_at);
  const gone = undone ?? a.undone_at;
  const made = a.kind === "bot.created" && !gone ? team.bots.find((b) => b.id === a.target) : undefined;
  // What it made on roll's platform: its Undo deletes it, as the person pressing it, so it asks first.
  const thing = madeLine(a);
  // Anything else it made on a canvas: the receipt opens its card there (it arrives on the live feed).
  const card = useCardLink(!made && !gone && !thing && a.kind !== "turn.lowered" && a.kind !== "steer.held" && a.kind !== "home.moved" && a.kind !== "fresh.needed" ? a.target : null);
  const Icon = ACTION_ICON[a.kind] ?? BotIcon;
  const undo = async () => {
    if (thing && !(await confirmAction(`Delete ${thing.thing} ${thing.id}? @${handle} made it in this chat.`, { action: "Delete", danger: true, keep: "Keep it" }))) return;
    setBusy(true);
    setError(null);
    try {
      const n = await viewerBots.undoAction(owner, handle, a.id);
      setUndone(n.undone_at ?? Math.floor(Date.now() / 1000));
      onChanged?.();
    } catch (e) {
      if (e instanceof ApiError && e.status === 409 && (e.body as { code?: string } | null)?.code === "undone") onChanged?.();
      else setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <li className="bot-arrive">
      <div className="flex min-w-0 items-center gap-2 text-[12.5px]">
        {made ? (
          <button type="button" onClick={() => openTeammate({ kind: "bot", owner: made.owner, handle: made.handle })} aria-label={`Open @${made.handle}`} className="shrink-0 rounded outline-none focus-visible:ring-2 focus-visible:ring-accent/60">
            <BotAvatar owner={made.owner} handle={made.handle} avatar={made.avatar} size={18} />
          </button>
        ) : (
          <span className="grid size-[18px] shrink-0 place-items-center text-subtle">
            <Icon aria-hidden className="size-3.5" />
          </span>
        )}
        <span className={`min-w-0 truncate ${gone ? "text-subtle line-through decoration-line-3" : "text-muted"}`}>
          {made ? (
            <ReceiptText text={a.text} handle={made.handle} owner={made.owner} />
          ) : thing ? (
            <MadeText thing={thing} />
          ) : card ? (
            <Link href={card.href} className="underline-offset-2 hover:text-fg hover:underline">
              {a.text}
            </Link>
          ) : (
            a.text
          )}
        </span>
        {a.import && (
          <span className="shrink-0 text-[11.5px]">
            <ImportProgress imp={a.import} />
          </span>
        )}
        {thing && a.link && !gone && (
          <Link href={a.link} className="inline-flex shrink-0 items-center gap-0.5 rounded px-1 text-[12px] text-muted underline-offset-2 transition-colors outline-none hover:text-fg hover:underline focus-visible:ring-2 focus-visible:ring-accent/60">
            Open
          </Link>
        )}
        {gone ? (
          <span className="shrink-0 text-[11.5px] text-subtle">Undone</span>
        ) : (
          a.undoable && (
            <button type="button" disabled={busy} onClick={() => void undo()} className="shrink-0 rounded px-1 text-[12px] text-muted underline-offset-2 transition-colors outline-none hover:text-fg hover:underline focus-visible:ring-2 focus-visible:ring-accent/60 disabled:opacity-50">
              {busy ? <Busy on>Undoing</Busy> : "Undo"}
            </button>
          )
        )}
      </div>
      {error && <p className="fade-in mt-0.5 pl-[26px] text-[12px] text-danger">{error}</p>}
    </li>
  );
}

/** "Made Redis rds_1 in Shop": its id in mono, its project in the foreground. */
function MadeText({ thing: t }: { thing: MadeLine }) {
  return (
    <>
      Made {t.thing} <span className="font-mono text-[0.95em] text-fg/85">{t.id}</span>
      {t.project && (
        <>
          {" "}in <span className="text-fg/85">{t.project}</span>
        </>
      )}
    </>
  );
}

/** "Made @docwriter" with the made bot's name a link to it. */
function ReceiptText({ text, owner, handle }: { text: string; owner: string; handle: string }) {
  const at = text.indexOf(`@${handle}`);
  if (at < 0) return <>{text}</>;
  return (
    <>
      {text.slice(0, at)}
      <BotName owner={owner} handle={handle} />
      {text.slice(at + handle.length + 1)}
    </>
  );
}

const AGENT_TONE: Record<LiveAgent["state"], { word: string; glyph: ReactNode }> = {
  running: { word: "Running", glyph: <span className="pulse-dot block size-1.5 rounded-full bg-accent" /> },
  waiting: { word: "Waiting", glyph: <span className="block size-1.5 rounded-full border border-muted" /> },
  done: { word: "Done", glyph: <Check aria-hidden className="size-3.5 text-muted" /> },
  failed: { word: "Failed", glyph: <X aria-hidden className="size-3.5 text-danger" /> },
  stopped: { word: "Stopped", glyph: <Square aria-hidden className="size-3.5 text-subtle" /> },
};

/** An agent's state as its mark (a running one breathes in the accent), and in a word. */
export const AgentGlyph = ({ state }: { state: LiveAgent["state"] }) => <>{AGENT_TONE[state].glyph}</>;
export const agentWord = (state: LiveAgent["state"]) => AGENT_TONE[state].word;

/** Where an agent in the chat opens: the canvas beside the chat on a bot's full page (`BotCanvas`), else the agents page. */
export const OpenAgent = createContext<((thread: string) => void) | null>(null);
const onAgentsPage = (thread: string) => showAgents({ kind: "thread", thread });

/**
 * The agents a working turn started (§5.13), a compact strip under its plan: one row each, its
 * title and state (a running one breathes in the accent), each opening its thread on the agents
 * canvas.
 */
export function AgentsStrip({ agents }: { agents: LiveAgent[] }) {
  const beside = useContext(OpenAgent);
  const open = beside ?? onAgentsPage;
  if (!agents.length) return null;
  return (
    <div className="bot-arrive rounded-xl border border-line px-3 py-2">
      <div className="flex items-center gap-2 pb-1 text-[11.5px] text-subtle">
        <Workflow aria-hidden className="size-3.5" />
        <span className="flex-1">{agents.length === 1 ? "An agent" : `${agents.length} agents`}</span>
        {!beside && (
          <button type="button" onClick={() => open(agents[0].thread)} className="text-muted transition-colors hover:text-fg">
            Open on the canvas
          </button>
        )}
      </div>
      <ul>
        {agents.map((a) => {
          const t = AGENT_TONE[a.state];
          return (
            <li key={a.thread}>
              <button type="button" onClick={() => open(a.thread)} className="flex h-7 w-full min-w-0 items-center gap-2 rounded-md px-1 text-left text-[12.5px] transition-colors outline-none hover:bg-fg/[0.04] focus-visible:ring-2 focus-visible:ring-accent/60">
                <span className="grid size-3.5 shrink-0 place-items-center" title={t.word}>
                  {t.glyph}
                </span>
                <span className={`min-w-0 flex-1 truncate ${a.state === "running" ? "text-fg/90" : "text-muted"}`}>{a.title || "An agent"}</span>
                <span className="shrink-0 text-[11px] text-subtle">{t.word}</span>
              </button>
            </li>
          );
        })}
      </ul>
    </div>
  );
}

/** When the turn is over: "2 agents ran", opening the first on the canvas. */
export function AgentsRan({ threads }: { threads: string[] }) {
  const open = useContext(OpenAgent) ?? onAgentsPage;
  if (!threads.length) return null;
  return (
    <button type="button" onClick={() => open(threads[0])} className="inline-flex items-center gap-1.5 text-[12px] text-subtle transition-colors hover:text-fg">
      <Workflow aria-hidden className="size-3.5" />
      {threads.length === 1 ? "An agent ran" : `${threads.length} agents ran`}
    </button>
  );
}

/**
 * roll's line about a manager's goal (a `progress` turn, no model): the goal and how far it is,
 * then each issue it names, every `#n` a link (the goal to its team view, an issue to its page).
 */
export function ProgressCard({ message, at, goalHref, issueHref }: { message: string; at: number; goalHref: (n: number) => string | null; issueHref: (n: number, goal: number | null) => string | null }) {
  const p = progressOf(message);
  const linked = (text: string) =>
    issueRefs(text).map((part, i) => {
      if (typeof part === "string") return <span key={i}>{part}</span>;
      const href = part.number === p.goal ? goalHref(part.number) : issueHref(part.number, p.goal);
      return href ? (
        <Link key={i} href={href} className="font-mono text-[0.95em] text-fg/90 underline-offset-2 hover:text-fg hover:underline">
          #{part.number}
        </Link>
      ) : (
        <span key={i} className="font-mono text-[0.95em]">
          #{part.number}
        </span>
      );
    });
  const [lead, digest] = splitDigest(p.head);
  return (
    <div role="group" aria-label="roll about the goal" className="bot-arrive flex gap-2.5 rounded-xl border border-line bg-fg/[0.02] px-3.5 py-3">
      <Target aria-hidden className="mt-0.5 size-3.5 shrink-0 text-subtle" />
      <div className="min-w-0 flex-1">
        <p className="text-[13px] leading-relaxed text-fg/90">
          {linked(lead)}
          {digest && <span className="text-muted">: {digest}</span>}
        </p>
        {p.items.length > 0 && (
          <ul className="mt-1.5 space-y-1">
            {p.items.map((it, i) => (
              <li key={i} className="text-[12.5px] leading-relaxed text-muted">
                {linked(it.text)}
              </li>
            ))}
          </ul>
        )}
        <p className="mt-1.5 text-[11px] text-subtle">
          roll · {new Date(at * 1000).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" })}
        </p>
      </div>
    </div>
  );
}

/** "Goal #18 Make retries configurable: 0 of 1 done · 1 quiet." → the goal, and how far it is. */
function splitDigest(head: string): [string, string | null] {
  const m = /^(Goal #\d+ .+?): (\d+ of \d+ done.*)$/.exec(head);
  return m ? [m[1], m[2]] : [head, null];
}
