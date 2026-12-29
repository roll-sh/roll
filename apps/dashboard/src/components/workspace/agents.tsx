import { useContext, useEffect, useState } from "react";
import type { AgentsData } from "@/lib/agents-store";
import type { Thread } from "@/lib/agents-api";
import { DeskOf, desksState } from "@/lib/desks";
import { type Answer, isNo } from "@/lib/known";
import { useAgentsOwner } from "@/lib/on-space";
import { useAgentsSnapshot, useHold } from "../agents/use-agents";
import { useAgentsConnection, useDemoParam } from "../agents/use-connection";
import { Pictured } from "../shell-context";

/**
 * The agents where the work is (docs/code/agents.md): how many work on Home, in the sidebar and
 * in a project (the threads in agent projects whose repository the project holds). An organisation's space shows
 * the organisation's.
 */
export const useAgents = (): AgentsData | null => useHeard().data;

/** Those, and whether they were heard. Nobody has any where there's no owner to have them, and on a roll without agents. */
function useHeard(): { data: AgentsData | null; said: Answer; retry?: () => void } {
  // On `?demo` the header's agents are the demo owner's: the sidebar and Home show the same ones.
  const conn = useAgentsConnection({ demo: useDemoParam(), ...useAgentsOwner() });
  // A neighbour's sidebar says what's known already: only the space they're in follows its agents live.
  const [of, pictured] = [useContext(DeskOf), useContext(Pictured)];
  useHold(!of || pictured || of === desksState().current ? conn.client : null);
  const snap = useAgentsSnapshot(conn.client);
  const none = conn.need || conn.none || isNo({ status: snap?.errorStatus });
  const said = snap?.loaded || none ? "here" : conn.error || snap?.error ? "lost" : "coming";
  return { data: snap?.data ?? null, said, retry: conn.retry };
}

/** For Home's sentence: whose they are is looked up again where that failed. They're lost until they're here, and so is what doesn't answer. */
export function useAgentsSaid(): { data: AgentsData | null; said: Answer } {
  const { data, said, retry } = useHeard();
  const [lost, lose] = useState(false);
  useEffect(() => {
    if (said !== "coming") lose(said === "lost");
    if (said === "here") return;
    const id = setTimeout(() => (said === "lost" ? retry?.() : lose(true)), said === "lost" ? 30_000 : 15_000);
    return () => clearTimeout(id);
  }, [said, retry]);
  return { data, said: said === "coming" && lost ? "lost" : said };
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
