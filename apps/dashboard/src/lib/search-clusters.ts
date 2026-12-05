/**
 * The part of the search client every page carries: the clusters the projects sidebar, Home and
 * the canvas list, the cluster a staged card makes on Deploy, and a cluster's usage
 * (`workspace-resources.ts`). A bundle keeps a module whole, so this is its own file:
 * `search-api.ts`, the rest of the client with its relevance and analytics tooling, loads with the
 * search pages. It re-exports this, and `searchApi` holds these calls too.
 */

import { groupDigits } from "./digits";
import { call } from "./roll-api";
import type { SearchCluster, SearchSettings, SearchUsage } from "./search-api";

export const clusterPath = (id: string) => `/v1/search/clusters/${encodeURIComponent(id)}`;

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
