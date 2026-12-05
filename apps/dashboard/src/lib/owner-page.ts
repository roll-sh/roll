/**
 * An owner's page (`/<owner>`), as logic: which tabs a viewer gets, and the Repositories tab's
 * search, filters and order, all read from and written to the URL (`?tab=repositories&q=…`) so a
 * filtered list can be shared.
 */

import { languageShares, type Owner, type Repo } from "./code-api";

export type OwnerTab = "overview" | "repositories" | "projects" | "people" | "settings";

/**
 * The tabs this viewer sees: everyone reads Overview and Repositories; the owner's members see its
 * projects and an org's People (the API shows members to members only), its managers the settings.
 */
export function ownerTabs(owner: Pick<Owner, "kind">, viewer: { member: boolean; manager: boolean }): OwnerTab[] {
  const tabs: OwnerTab[] = ["overview", "repositories"];
  if (viewer.member) tabs.push("projects");
  if (owner.kind === "org" && viewer.member) tabs.push("people");
  if (viewer.manager) tabs.push("settings");
  return tabs;
}

/** The tab a URL asks for, if this viewer has it; Overview otherwise. */
export function pickTab(asked: string | undefined, tabs: OwnerTab[]): OwnerTab {
  return tabs.find((t) => t === asked) ?? "overview";
}

export type RepoType = "all" | "public" | "private" | "mirrors";
export type RepoSort = "updated" | "name" | "merges";

export interface RepoFilter {
  q: string;
  language: string;
  type: RepoType;
  sort: RepoSort;
}

const TYPES: RepoType[] = ["all", "public", "private", "mirrors"];
const SORTS: RepoSort[] = ["updated", "name", "merges"];

export function readFilter(search: Record<string, string | undefined>): RepoFilter {
  return {
    q: (search.q ?? "").trim(),
    language: search.language ?? "",
    type: TYPES.find((t) => t === search.type) ?? "all",
    sort: SORTS.find((s) => s === search.sort) ?? "updated",
  };
}

/** The filter as a query (`?tab=repositories&q=…`), leaving out what's the default. */
export function filterQuery(f: RepoFilter): string {
  const p = new URLSearchParams({ tab: "repositories" });
  if (f.q) p.set("q", f.q);
  if (f.language) p.set("language", f.language);
  if (f.type !== "all") p.set("type", f.type);
  if (f.sort !== "updated") p.set("sort", f.sort);
  return `?${p.toString()}`;
}

/** A repo's main language (most bytes), if it has any. */
export const mainLanguage = (r: Repo) => languageShares(r.languages)[0]?.name ?? null;

/** The languages the owner's repos are mostly in, for the filter: by how many repos, then by name. */
export function repoLanguages(repos: Repo[]): string[] {
  const n = new Map<string, number>();
  for (const r of repos) {
    const l = mainLanguage(r);
    if (l) n.set(l, (n.get(l) ?? 0) + 1);
  }
  return [...n].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0])).map(([l]) => l);
}

/** The Repositories tab: what matches the search (name or description), language and type, in order. */
export function filterRepos(repos: Repo[], f: RepoFilter): Repo[] {
  const q = f.q.toLowerCase();
  const shown = repos.filter(
    (r) =>
      (!q || r.name.toLowerCase().includes(q) || (r.description ?? "").toLowerCase().includes(q)) &&
      (!f.language || mainLanguage(r) === f.language) &&
      (f.type === "all" || (f.type === "mirrors" ? r.remote !== null : r.visibility === f.type)),
  );
  const by: Record<RepoSort, (a: Repo, b: Repo) => number> = {
    updated: (a, b) => b.updated_at - a.updated_at,
    name: (a, b) => a.name.localeCompare(b.name, "en", { numeric: true }),
    merges: (a, b) => b.stats.merges_today - a.stats.merges_today || b.stats.changesets - a.stats.changesets,
  };
  return shown.sort((a, b) => by[f.sort](a, b) || a.name.localeCompare(b.name));
}

/** Overview's repositories: the busiest first (merges today, then history), up to `n`. */
export function topRepos(repos: Repo[], n = 6): Repo[] {
  return [...repos].sort((a, b) => b.stats.merges_today - a.stats.merges_today || b.stats.changesets - a.stats.changesets || b.updated_at - a.updated_at).slice(0, n);
}

/** Merges per day across every repo, oldest first (the repos' 30-day series, summed). */
export function mergesDaily(repos: Repo[]): number[] {
  const len = Math.max(0, ...repos.map((r) => r.stats.merges_daily?.length ?? 0));
  const out = Array.from({ length: len }, () => 0);
  for (const r of repos) {
    const d = r.stats.merges_daily ?? [];
    // Series end on today: align them at the end.
    d.forEach((v, i) => (out[len - d.length + i] += v));
  }
  return out;
}

/** Bytes per language across every repo. */
export function ownerLanguages(repos: Repo[]): Record<string, number> {
  const out: Record<string, number> = {};
  for (const r of repos) for (const [l, b] of Object.entries(r.languages)) out[l] = (out[l] ?? 0) + b;
  return out;
}
