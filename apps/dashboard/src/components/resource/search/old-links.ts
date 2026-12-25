import { searchOf, type Asked } from "../address";

/** Where each tab of the old page went, by its name in the hash. */
const NOW: Record<string, Asked> = {
  indices: { place: "indexes" },
  analyze: { place: "indexes" },
  discover: { place: "discover" },
  console: { place: "console" },
  branches: { place: "branches" },
  relevance: { place: "searches", make: "words" },
  performance: { place: "slow" },
  connectors: { place: "tools", item: "connectors" },
  pipelines: { place: "tools", item: "pipelines" },
  inference: { place: "tools", item: "models" },
  playground: { place: "tools", item: "compare" },
  alerts: { place: "tools", item: "watches" },
  snapshots: { place: "tools", item: "snapshots" },
  settings: { place: "settings" },
};

type Cluster = { id: string; name: string; parent_id: string | null; flavor: string };
type Project = { id: string; resources: readonly { kind: string; ref: string }[] };

/** The card a cluster opens from: its own, or for a branch the one it was made from, however far up. */
export function homeOf(id: string, clusters: readonly Cluster[], projects: readonly Project[]) {
  const asked = clusters.find((c) => c.id === id) ?? clusters.find((c) => c.name === id);
  for (let c = asked, steps = 0; c && steps < 100; c = clusters.find((p) => p.id === c!.parent_id), steps++) {
    const { id: ref } = c;
    const project = projects.find((p) => p.resources.some((r) => r.kind === "search" && r.ref === ref));
    if (project) return { project: project.id, card: "search:" + ref, cluster: asked!, branch: c === asked ? undefined : asked!.name };
  }
}

/** An old link's page now. What it looks for in Discover isn't in it: an address holds nothing that's stored. */
export const hrefNow = (hash: string, { project, card, branch }: NonNullable<ReturnType<typeof homeOf>>) => `/dashboard/projects/${encodeURIComponent(project)}${searchOf({ card, branch, ...NOW[hash.slice(1).split("?")[0]] })}`;
