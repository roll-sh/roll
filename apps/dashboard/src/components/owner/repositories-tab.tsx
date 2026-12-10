import { useNavigate } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { Select } from "@/components/agents/ui/select";
import { Link } from "@/components/link";
import { Search } from "lucide-react";
import type { Repo } from "@/lib/code-api";
import { filterQuery, filterRepos, repoLanguages, type RepoFilter, type RepoSort, type RepoType } from "@/lib/owner-page";
import { Empty, RepoList } from "./owner-repos";

/*
 * An owner's Repositories tab: the list with its search and its Type, Language and Sort filters.
 * Its own module, loaded when the tab opens: its filters are Base UI selects, which an owner's
 * Overview and a repository's page don't need.
 */

const TYPES: { value: RepoType; label: string }[] = [
  { value: "all", label: "All" },
  { value: "public", label: "Public" },
  { value: "private", label: "Private" },
  { value: "mirrors", label: "Mirrors" },
];
const SORTS: { value: RepoSort; label: string }[] = [
  { value: "updated", label: "Last updated" },
  { value: "name", label: "Name" },
  { value: "stars", label: "Stars" },
  { value: "merges", label: "Merges today" },
];

/** A filter's button: as tall as the search field beside it, as wide as what it says. */
const select = "h-8 w-auto min-w-0 font-medium";
/** The Language filter's "all": the list can't hold an empty value. */
const ANY = "\u0000any";

/**
 * Repositories: search by name or description, filter by language and type, sort. The filter lives
 * in the URL (replaced as it changes, so Back leaves the page rather than each keystroke).
 */
export function OwnerRepositories({ owner, repos, filter, now }: { owner: string; repos: Repo[]; filter: RepoFilter; now: number }) {
  const navigate = useNavigate();
  const [q, setQ] = useState(filter.q);
  useEffect(() => setQ(filter.q), [filter.q]);
  const go = (f: RepoFilter) => void navigate({ href: `/${owner}${filterQuery(f)}`, replace: true, resetScroll: false });
  // The search box writes the URL once typing pauses.
  useEffect(() => {
    if (q.trim() === filter.q) return;
    const t = setTimeout(() => go({ ...filter, q: q.trim() }), 200);
    return () => clearTimeout(t);
  }, [q]);

  const shown = filterRepos(repos, filter);
  const languages = repoLanguages(repos);
  const showTypes = TYPES.filter((t) => t.value === "all" || t.value === filter.type || repos.some((r) => (t.value === "mirrors" ? r.remote !== null : r.visibility === t.value)));
  const filtered = filter.q || filter.language || filter.type !== "all";
  return (
    <section>
      <div className="flex flex-col gap-2 sm:flex-row sm:items-center">
        <label className="relative min-w-0 flex-1">
          <span className="sr-only">Find a repository</span>
          <Search className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-subtle" />
          <input
            type="search"
            value={q}
            onChange={(e) => setQ(e.target.value)}
            placeholder="Find a repository…"
            className="h-8 w-full rounded-lg border border-line-2 bg-bg pr-2 pl-8 text-[13px] text-fg outline-none placeholder:text-subtle focus-visible:border-accent"
          />
        </label>
        <div className="flex flex-wrap gap-2">
          <Select
            label="Type"
            className={select}
            value={filter.type}
            onChange={(type) => go({ ...filter, type })}
            options={showTypes.map((t) => ({ value: t.value, label: t.value === "all" ? "Type: all" : t.label }))}
          />
          <Select
            label="Language"
            className={select}
            value={filter.language || ANY}
            onChange={(l) => go({ ...filter, language: l === ANY ? "" : l })}
            options={[{ value: ANY, label: "Language: all" }, ...[...new Set([...languages, ...(filter.language ? [filter.language] : [])])].map((l) => ({ value: l, label: l }))]}
          />
          <Select
            label="Sort"
            className={select}
            value={filter.sort}
            onChange={(sort) => go({ ...filter, sort })}
            options={SORTS.map((o) => ({ value: o.value, label: o.value === "updated" ? "Sort: last updated" : o.label }))}
          />
        </div>
      </div>
      {filtered && (
        <p className="mt-4 flex flex-wrap items-center gap-x-3 text-[13px] text-muted">
          <span>
            <span className="font-mono text-fg tabular-nums">{shown.length}</span> result{shown.length === 1 ? "" : "s"}
            {filter.q && (
              <>
                {" "}
                for <span className="text-fg">&ldquo;{filter.q}&rdquo;</span>
              </>
            )}
          </span>
          <Link href={`/${owner}?tab=repositories`} className="text-accent hover:underline">
            Clear filter
          </Link>
        </p>
      )}
      {shown.length === 0 ? (
        <div className="mt-4">
          <Empty>{filtered ? "No repository matches." : "No repositories here yet."}</Empty>
        </div>
      ) : (
        <div className="mt-4">
          <RepoList repos={shown} now={now} />
        </div>
      )}
    </section>
  );
}
