import type { AgentsData } from "@/lib/agents-store";
import type { Thread } from "@/lib/agents-api";
import { showAgents } from "@/lib/agents-surface";
import { useAgentsSnapshot, useHold } from "../agents/use-agents";
import { useAgentsConnection, useDemoParam } from "../agents/use-connection";

/**
 * The agents where the work is (docs/code/agents.md): recent threads on Home, and how many work
 * in a project on its sidebar row. A thread's row opens its conversation on the agents page.
 * A project's agents are the threads in agent projects whose repository the project holds.
 */
export function useAgents(): AgentsData | null {
  return useAgentsState().data;
}

/** The agents, or why there are none to show (signed out, no owner yet, the API down). */
export function useAgentsState(): { data: AgentsData | null; problem: string | null } {
  // On `?demo` the header's agents are the demo owner's: the sidebar and Home show the same ones.
  const conn = useAgentsConnection({ demo: useDemoParam() });
  useHold(conn.client);
  const data = useAgentsSnapshot(conn.client)?.data ?? null;
  return { data, problem: data ? null : conn.error };
}

const ORDER: Record<Thread["status"], number> = { waiting: 0, running: 1, starting: 1, error: 2, idle: 3 };
const DAY = 24 * 60 * 60 * 1000;

/** Live threads first (waiting on you, then running, then failed), then the last day's, newest first. */
export function threadsOf(data: AgentsData, repos?: ReadonlySet<string>): Thread[] {
  const now = Date.now();
  const inRepo = (t: Thread) => {
    if (!repos) return true;
    const r = data.projects.get(t.project)?.value.repo;
    return !!r && repos.has(`${r.owner}/${r.repo}`);
  };
  return [...data.threads.values()]
    .map((r) => r.value)
    .filter((t) => t.archived_at === null && t.lineage?.relation !== "subagent" && inRepo(t) && (t.status !== "idle" || now - t.updated_at < DAY))
    .sort((a, b) => ORDER[a.status] - ORDER[b.status] || b.updated_at - a.updated_at);
}

function Dot({ status }: { status: Thread["status"] }) {
  const cls =
    status === "running" || status === "starting"
      ? "bg-accent pulse-dot"
      : status === "waiting"
        ? "shadow-[inset_0_0_0_1.5px_var(--accent)]"
        : status === "error"
          ? "bg-danger"
          : "bg-subtle";
  // A block: an inline `<i>` takes no size, and the dot didn't show.
  return <i aria-hidden className={`block size-1.5 shrink-0 rounded-full ${cls}`} />;
}

const LABEL: Record<Thread["status"], string> = { running: "Working", starting: "Starting", waiting: "Waiting for you", error: "Failed", idle: "Done" };

export function AgentRow({ thread }: { thread: Thread }) {
  const busy = thread.status === "running" || thread.status === "starting";
  const line = thread.status === "waiting" ? LABEL.waiting : (busy && thread.activity) || LABEL[thread.status];
  return (
    <button
      onClick={() => showAgents({ kind: "thread", thread: thread.id })}
      className="group flex w-full items-start gap-2 rounded-md px-2 py-1.5 text-left transition-colors hover:bg-fg/[0.04]"
      title={thread.title}
    >
      <span className="mt-[5px]">
        <Dot status={thread.status} />
      </span>
      <span className="min-w-0 flex-1 leading-tight">
        <span className={`block truncate text-[12.5px] ${thread.status === "idle" ? "text-muted" : "text-fg"}`}>{thread.title || "New agent"}</span>
        <span className={`mt-0.5 block truncate text-[10.5px] ${busy ? "shimmer text-muted" : thread.status === "waiting" ? "text-accent" : "text-subtle"}`}>{line}</span>
      </span>
    </button>
  );
}

/** The threads that are live: waiting on you, working or failed. */
export function liveThreads(data: AgentsData): Thread[] {
  return threadsOf(data).filter((t) => t.status !== "idle");
}
