import type { AgentsData } from "@/lib/agents-store";
import type { Thread } from "@/lib/agents-api";
import { useAgentsSnapshot, useHold } from "../agents/use-agents";
import { useAgentsConnection, useDemoParam } from "../agents/use-connection";

/**
 * The agents where the work is (docs/code/agents.md): how many work on Home, in the sidebar and
 * in a project (the threads in agent projects whose repository the project holds).
 */
export function useAgents(): AgentsData | null {
  // On `?demo` the header's agents are the demo owner's: the sidebar and Home show the same ones.
  const conn = useAgentsConnection({ demo: useDemoParam() });
  useHold(conn.client);
  return useAgentsSnapshot(conn.client)?.data ?? null;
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

/** The threads that are live: waiting on you, working or failed. */
export function liveThreads(data: AgentsData): Thread[] {
  return threadsOf(data).filter((t) => t.status !== "idle");
}
