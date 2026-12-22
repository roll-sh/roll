import { ArrowUp, Bot } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { DEMO_OWNER } from "@/lib/agents-client";
import { composeGoal } from "@/lib/agents-compose";
import type { AgentsData } from "@/lib/agents-store";
import { showAgents } from "@/lib/agents-surface";
import { askBot } from "@/lib/bots-palette";
import { openTeammate } from "@/lib/bots-panel";
import { useRoster } from "@/lib/bots-roster";
import { errorText } from "@/lib/error-text";
import { useDemoParam, useShownOwner } from "../agents/use-connection";
import { RosterHead } from "../bots/sidebar-bots";
import { threadsOf } from "./agents";

/** Picked instead of a bot: the agents' own prompt bar. */
const AGENTS = "agents";
/** The bots offered by name; the rest are in the sidebar and ⌘K. */
const FACES = 5;

/**
 * Home's prompt: say what should get done and to whom. The viewer's bots stand under it by their
 * living faces, in the sidebar's order, the first one picked; sending says it in the viewer's chat
 * with that bot, which opens beside the page. "Agents" (and a roll with no bots) puts it in the
 * agents' own prompt bar instead (lib/agents-compose `composeGoal`), where the project and the
 * model show before anything starts. `ideas` are goals that fit what the workspace holds; one
 * fills the box, never sends.
 */
export function HomePrompt({ agents, problem, ideas }: { agents: AgentsData | null; problem: string | null; ideas: string[] }) {
  const shown = useShownOwner();
  const demo = useDemoParam();
  const owner = demo ? DEMO_OWNER : (shown?.owner ?? null);
  const roster = useRoster().bots.filter((r) => r.kind !== "off");
  const [picked, setPicked] = useState<string | null>(null);
  const [text, setText] = useState("");
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const area = useRef<HTMLTextAreaElement>(null);
  const to = picked === AGENTS ? null : (roster.find((r) => r.bot.id === picked) ?? roster[0] ?? null);
  const ask = to ? `What should ${to.bot.display_name} get done?` : "What should the agents get done?";

  // Grows with the text, up to six lines.
  useEffect(() => {
    const el = area.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 144)}px`;
  }, [text]);

  const send = async () => {
    const goal = text.trim();
    if (!goal || sending) return;
    if (to) {
      setSending(true);
      setError(null);
      try {
        await askBot(to.bot.owner, to.bot.handle, goal);
        setText("");
        openTeammate({ kind: "bot", owner: to.bot.owner, handle: to.bot.handle });
      } catch (e) {
        setError(errorText(e));
      }
      return setSending(false);
    }
    // No owner yet (signed out, or none made): the agents say what's missing; the goal stays here.
    if (!owner) return showAgents({ kind: "new" });
    composeGoal(owner, goal);
    setText("");
    showAgents({ kind: "canvas" });
  };
  const pick = (id: string) => {
    setPicked(id);
    setError(null);
    area.current?.focus();
  };

  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        void send();
      }}
    >
      <div className="rounded-2xl border border-line-2 bg-raised shadow-float inset-shadow-highlight transition-colors duration-150 focus-within:border-line-3">
        <textarea
          ref={area}
          rows={2}
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key !== "Enter" || e.shiftKey || e.nativeEvent.isComposing) return;
            e.preventDefault();
            void send();
          }}
          aria-label={ask}
          placeholder={ask}
          className="block min-h-[4.5rem] w-full resize-none bg-transparent px-4 pt-3.5 text-[15px] leading-6 tracking-[-0.01em] outline-none placeholder:text-subtle"
        />
        <div className="flex items-center gap-2 px-2.5 pb-2.5">
          {roster.length > 0 ? (
            <div role="radiogroup" aria-label="Who gets it" className="scroll-fade-x flex min-w-0 flex-1 items-center gap-1 overflow-x-auto [scrollbar-width:none]">
              {roster.slice(0, FACES).map((r) => (
                <Who key={r.bot.id} on={to === r} label={r.bot.display_name} onPick={() => pick(r.bot.id)}>
                  <RosterHead row={r} size={20} />
                </Who>
              ))}
              <Who on={!to} label="Agents" onPick={() => pick(AGENTS)}>
                <span className="grid size-5 place-items-center">
                  <Bot className="size-4" />
                </span>
              </Who>
            </div>
          ) : (
            <div className="flex min-h-7 min-w-0 flex-1 items-center px-1.5 text-[11.5px] text-subtle">
              <AgentsLine agents={agents} problem={problem} />
            </div>
          )}
          <button
            type="submit"
            disabled={!text.trim() || sending}
            aria-label={to ? `Send to ${to.bot.display_name}` : "Send to the agents"}
            title={`${to ? `Send to ${to.bot.display_name}` : "Send to the agents"} (Enter)`}
            className="grid size-8 shrink-0 place-items-center rounded-full bg-fg text-bg transition-opacity duration-150 disabled:opacity-25"
          >
            <ArrowUp className="size-4" strokeWidth={2.25} />
          </button>
        </div>
      </div>
      {error && (
        <p role="alert" className="fade-in mt-2 px-1 text-[12px] text-danger">
          {error}
        </p>
      )}
      {ideas.length > 0 && !text && (
        <div className="scroll-fade-x mt-2.5 flex gap-1.5 overflow-x-auto [scrollbar-width:none]">
          {ideas.map((idea) => (
            <button
              key={idea}
              type="button"
              onClick={() => {
                setText(idea);
                area.current?.focus();
              }}
              className="shrink-0 rounded-full border border-line-2 px-3 py-1 text-[12px] text-muted transition-colors duration-150 hover:border-line-3 hover:text-fg"
            >
              {idea}
            </button>
          ))}
        </div>
      )}
    </form>
  );
}

/** One who can get it: a face and a name, the picked one lit. */
function Who({ on, label, onPick, children }: { on: boolean; label: string; onPick: () => void; children: ReactNode }) {
  return (
    <button
      type="button"
      role="radio"
      aria-checked={on}
      onClick={onPick}
      className={`flex h-8 shrink-0 items-center gap-1.5 rounded-full border pr-3 pl-1.5 text-[12.5px] transition-colors duration-150 outline-none focus-visible:ring-2 focus-visible:ring-accent/60 ${on ? "border-line-3 bg-fg/[0.07] font-medium text-fg" : "border-transparent text-muted hover:bg-fg/[0.04] hover:text-fg"}`}
    >
      {children}
      {label}
    </button>
  );
}

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** What the agents are doing right now, or why there are none to say it about. */
function AgentsLine({ agents, problem }: { agents: AgentsData | null; problem: string | null }) {
  if (!agents) return <span className={`min-w-0 text-pretty ${problem ? "" : "shimmer"}`}>{problem ?? "Connecting to your agents…"}</span>;
  const threads = threadsOf(agents);
  const waiting = threads.filter((t) => t.status === "waiting").length;
  const working = threads.filter((t) => t.status === "running" || t.status === "starting").length;
  const machines = [...agents.machines.values()].map((r) => r.value);
  const online = machines.filter((m) => m.online).length;
  if (!machines.length)
    return (
      <span className="min-w-0 text-pretty">
        No computer connected yet: run <code className="font-mono text-[11px] whitespace-nowrap text-muted">roll agent up</code> on one.
      </span>
    );
  return (
    <span className="flex min-w-0 items-center gap-3 truncate">
      {waiting > 0 && (
        <span className="flex items-center gap-1.5 text-accent">
          <i aria-hidden className="size-1.5 rounded-full shadow-[inset_0_0_0_1.5px_var(--accent)]" />
          {waiting} waiting for you
        </span>
      )}
      {working > 0 && (
        <span className="flex items-center gap-1.5 text-muted">
          <i aria-hidden className="pulse-dot size-1.5 rounded-full bg-accent" />
          {working} working
        </span>
      )}
      {!waiting && !working && <span>No agents running</span>}
      <span className="truncate max-sm:hidden">
        {online} of {plural(machines.length, "computer", "computers")} online
      </span>
    </span>
  );
}
