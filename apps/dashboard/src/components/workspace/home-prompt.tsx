import { HorizonMark } from "@roll/brand";
import { ArrowUp } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { DEMO_OWNER } from "@/lib/agents-client";
import { composeGoal } from "@/lib/agents-compose";
import type { AgentsData } from "@/lib/agents-store";
import { showAgents } from "@/lib/agents-surface";
import { useDemoParam, useShownOwner } from "../agents/use-connection";
import { useMarkState } from "../mark-state";
import { threadsOf } from "./agents";

/**
 * "What should the agents get done?" on Home: the agents' prompt bar, reachable before the canvas
 * is open. Sending puts the goal in that bar and opens the agents over the page (lib/agents-compose
 * `composeGoal`), where the project and the model show before anything starts. `ideas` are goals
 * that fit what the workspace holds; one fills the box, never sends.
 */
export function HomePrompt({ agents, problem, ideas }: { agents: AgentsData | null; problem: string | null; ideas: string[] }) {
  const { state } = useMarkState();
  const shown = useShownOwner();
  const demo = useDemoParam();
  const owner = demo ? DEMO_OWNER : (shown?.owner ?? null);
  const [text, setText] = useState("");
  const area = useRef<HTMLTextAreaElement>(null);

  // Grows with the text, up to five lines.
  useEffect(() => {
    const el = area.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 110)}px`;
  }, [text]);

  const send = () => {
    const goal = text.trim();
    if (!goal) return;
    // No owner yet (signed out, or none made): the agents say what's missing; the goal stays here.
    if (!owner) return showAgents({ kind: "new" });
    composeGoal(owner, goal);
    setText("");
    showAgents({ kind: "canvas" });
  };

  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        send();
      }}
      className="rounded-xl border border-line-2 bg-raised shadow-float inset-shadow-highlight transition-colors duration-150 focus-within:border-line-3"
    >
      <div className="flex items-start gap-3 px-3.5 pt-3.5">
        <span className="mt-px shrink-0">
          <HorizonMark state={state} size={22} interactive={false} label="" />
        </span>
        <textarea
          ref={area}
          rows={1}
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key !== "Enter" || e.shiftKey || e.nativeEvent.isComposing) return;
            e.preventDefault();
            send();
          }}
          aria-label="What should the agents get done?"
          placeholder="What should the agents get done?"
          className="min-h-[22px] min-w-0 flex-1 resize-none bg-transparent text-[14px] leading-[22px] outline-none placeholder:text-subtle"
        />
        <button
          type="submit"
          disabled={!text.trim()}
          aria-label="Send to the agents"
          title="Send to the agents (Enter)"
          className="grid size-7 shrink-0 place-items-center rounded-lg bg-fg text-bg transition-opacity duration-150 disabled:opacity-25"
        >
          <ArrowUp className="size-4" strokeWidth={2.25} />
        </button>
      </div>
      {ideas.length > 0 && (
        <div className="flex flex-wrap gap-1.5 px-3.5 pt-3 pl-[3.125rem]">
          {ideas.map((idea) => (
            <button
              key={idea}
              type="button"
              onClick={() => {
                setText(idea);
                area.current?.focus();
              }}
              className="rounded-full border border-line-2 px-2.5 py-1 text-[11.5px] text-muted transition-colors duration-150 hover:border-line-3 hover:text-fg"
            >
              {idea}
            </button>
          ))}
        </div>
      )}
      <div className="mt-3.5 flex min-h-9 items-center gap-3 border-t border-line px-3.5 py-2 text-[11.5px] text-subtle">
        <AgentsLine agents={agents} problem={problem} />
        <button type="button" onClick={() => showAgents({ kind: "canvas" })} className="ml-auto shrink-0 text-muted transition-colors hover:text-fg">
          Open agents <kbd className="ml-1 font-mono text-[10px] text-subtle">⌘J</kbd>
        </button>
      </div>
    </form>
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
