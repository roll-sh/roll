import { useEffect, useState } from "react";
import type { ProjectChoice } from "@/lib/agents-services";
import { useAgents } from "./use-agents";

/** How long one read of the owner's roll projects serves every card that asks. */
const FRESH_MS = 60_000;
const cache = new Map<string, { at: number; list: Promise<ProjectChoice[]> }>();

/**
 * The roll projects (the workspace's, each with its own page) holding the owner's repos, read once
 * a minute for every card on the canvas; empty where they can't be read (the demo without them, a
 * failed read).
 */
export function useRollProjects(): ProjectChoice[] {
  const { owner, services } = useAgents();
  const [list, setList] = useState<ProjectChoice[]>([]);
  useEffect(() => {
    const read = services?.projects;
    if (!read) return;
    let live = true;
    let hit = cache.get(owner);
    if (!hit || Date.now() - hit.at > FRESH_MS) {
      hit = { at: Date.now(), list: read(owner).catch(() => []) };
      cache.set(owner, hit);
    }
    void hit.list.then((l) => live && setList(l));
    return () => {
      live = false;
    };
  }, [services, owner]);
  return list;
}

/** The roll project a repo is in, when exactly one holds it. */
export function rollProjectOf(projects: readonly ProjectChoice[], repo: { owner: string; repo: string } | null | undefined): ProjectChoice | undefined {
  if (!repo) return undefined;
  const ref = `${repo.owner}/${repo.repo}`.toLowerCase();
  const holding = projects.filter((p) => p.repos.some((r) => r.toLowerCase() === ref));
  return holding.length === 1 ? holding[0] : undefined;
}
