import { openHref, searchOf, type Asked } from "../address";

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
  usage: { place: "settings", item: "limits" },
  settings: { place: "settings" },
};

type Cluster = { id: string; name: string; parent_id: string | null; flavor: string };
type Project = { id: string; resources: readonly { kind: string; ref: string }[] };

/** The one a link names, by its id or its name. */
export const named = <C extends { id: string; name: string }>(id: string, clusters: readonly C[]) => clusters.find((c) => c.id === id) ?? clusters.find((c) => c.name === id);

/** The card a cluster opens from: its own, or for a branch the one it was made from, however far up. */
export function homeOf(id: string, clusters: readonly Cluster[], projects: readonly Project[]) {
  const asked = named(id, clusters);
  for (let c = asked, steps = 0; c && steps < 100; c = clusters.find((p) => p.id === c!.parent_id), steps++) {
    const { id: ref } = c;
    const project = projects.find((p) => p.resources.some((r) => r.kind === "search" && r.ref === ref));
    if (project) return { project: project.id, card: "search:" + ref, cluster: asked!, branch: c === asked ? undefined : asked!.name };
  }
}

const placeOf = (hash: string) => NOW[hash.slice(1).split("?")[0]];
/** What a link to Discover looks for stays behind the `#`, which no server is told. That place fills it in and takes it out. */
const viewOf = (hash: string) => (hash.startsWith("#discover?") ? hash : "");

/** An old link's page now. */
export const hrefNow = (hash: string, { project, card, branch }: NonNullable<ReturnType<typeof homeOf>>) => `/dashboard/projects/${encodeURIComponent(project)}${searchOf({ card, branch, ...placeOf(hash) })}${viewOf(hash)}`;
/** The same for one in no project. */
export const aloneNow = (hash: string, id: string) => openHref("search:" + id, placeOf(hash)) + viewOf(hash);
