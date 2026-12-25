/**
 * The part of the search client every page carries: the clusters the projects sidebar, Home and
 * the canvas list, the cluster a staged card makes on Deploy, and a cluster's usage
 * (`workspace-resources.ts`). A bundle keeps a module whole, so this is its own file:
 * `search-api.ts`, the rest of the client with its relevance and analytics tooling, loads with the
 * search pages. It re-exports this, and `searchApi` holds these calls too.
 */

import { groupDigits } from "./digits";
import type { Look } from "./look";
import { call } from "./roll-api";
import type { SearchCluster, SearchSettings, SearchUsage } from "./search-api";

export const clusterPath = (id: string) => `/v1/search/clusters/${encodeURIComponent(id)}`;

/** One that reached what it may cost this month answers nobody until its limit is raised. */
export const searchLook = (c: Pick<SearchCluster, "status" | "spend_capped_at">): Look =>
  c.spend_capped_at ? { says: "Stopped", tone: "bad" } : c.status.state === "loaded" ? { says: "Running", tone: "good" } : { says: "Asleep", tone: "quiet" };

/** Why one somebody deleted is in the list again, for its first week there. */
export function stoppedDelete(c: Pick<SearchCluster, "delete_stopped">, now = Date.now() / 1000) {
  const d = c.delete_stopped;
  if (!d || now - d.shown_at > 7 * 86_400) return null;
  return `deletion didn't finish${d.began_at ? ` on ${dayOf.format(d.began_at * 1000)}` : ""}. Delete it again if you don't need it.`;
}
const dayOf = new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric" });

export const clustersApi = {
  list: () => call<SearchCluster[]>("GET", "/v1/search/clusters"),
  /** A cluster of your own, or with `projectId` one made in that project (`X-Roll-Project`): your
   * role there decides it (admin and owner), and the project is its home, so its members reach it.
   * `backups: false` leaves out the daily snapshot policy new clusters get. */
  create: (name: string, settings: Partial<SearchSettings> & { backups?: false }, projectId?: string) =>
    call<SearchCluster>("POST", "/v1/search/clusters", { name, ...settings }, projectId ? { "x-roll-project": projectId } : undefined),
  usage: (id: string, days = 30) => call<SearchUsage>("GET", `${clusterPath(id)}/usage?days=${days}`),
};

/** A count as a card shows it: grouped digits up to 9,999, then 12.3k, 4.56M, 1.23B. */
export function formatCount(n: number | null | undefined) {
  if (n == null) return "—";
  if (n < 10_000) return groupDigits(n);
  if (n < 1e6) return `${(n / 1e3).toFixed(1)}k`;
  if (n < 1e9) return `${(n / 1e6).toFixed(n < 1e7 ? 2 : 1)}M`;
  return `${(n / 1e9).toFixed(2)}B`;
}
