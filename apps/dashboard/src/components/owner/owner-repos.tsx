import { useNavigate } from "@tanstack/react-router";
import { GitMerge, Search } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { VisibilityBadge } from "@/components/code/shared";
import { Link } from "@/components/link";
import { Languages, Sparkline } from "@/components/repo/meta";
import type { Repo } from "@/lib/code-api";
import { filterQuery, filterRepos, mainLanguage, mergesDaily, ownerLanguages, repoLanguages, topRepos, type RepoFilter, type RepoSort, type RepoType } from "@/lib/owner-page";
import { formatCount } from "@/lib/redis-api";
import { ago } from "@/lib/time";

const SIDE = "text-[12px] font-medium tracking-wide text-subtle uppercase";

/** Overview: the busiest repositories as cards, and the owner's activity and languages beside them. */
export function OwnerOverview({ owner, repos, now }: { owner: string; repos: Repo[]; now: number }) {
  const top = topRepos(repos);
  const daily = mergesDaily(repos);
  const month = daily.reduce((s, n) => s + n, 0);
  const languages = ownerLanguages(repos);
  return (
    <div className="grid gap-10 lg:grid-cols-[minmax(0,1fr)_20rem]">
      <section className="min-w-0">
        <div className="mb-4 flex items-baseline justify-between gap-4">
          <h2 className="text-[15px] font-semibold tracking-[-0.02em]">{repos.length > top.length ? "Popular repositories" : "Repositories"}</h2>
          {repos.length > top.length && (
            <Link href={`/${owner}?tab=repositories`} className="text-[13px] text-accent hover:underline">
              All {repos.length}
            </Link>
          )}
        </div>
        {top.length === 0 ? (
          <Empty>No repositories here yet.</Empty>
        ) : (
          <ul className="grid gap-3 sm:grid-cols-2">
            {top.map((r) => (
              <RepoCard key={r.id} repo={r} now={now} />
            ))}
          </ul>
        )}
      </section>
      <aside className="min-w-0 space-y-8">
        <section>
          <h2 className={SIDE}>Activity</h2>
          <div className="mt-3 rounded-xl border border-line bg-panel p-4">
            <p className="text-[13px] text-muted">
              <span className="font-mono text-[20px] font-semibold tracking-[-0.04em] text-fg tabular-nums">{formatCount(month)}</span>{" "}
              {month === 1 ? "merge" : "merges"} in the last 30 days
            </p>
            <div className="mt-3 text-fg">
              {daily.length > 1 ? <Sparkline values={daily} width={286} height={44} /> : <p className="text-[12px] text-subtle">Nothing landed yet.</p>}
            </div>
          </div>
        </section>
        {Object.keys(languages).length > 0 && (
          <section>
            <h2 className={SIDE}>Languages</h2>
            <div className="mt-3">
              <Languages languages={languages} />
            </div>
          </section>
        )}
      </aside>
    </div>
  );
}

function RepoCard({ repo: r, now }: { repo: Repo; now: number }) {
  const lang = mainLanguage(r);
  return (
    <li className="flex min-w-0 flex-col rounded-xl border border-line bg-panel p-4 transition-colors duration-150 hover:border-line-2">
      <p className="flex min-w-0 items-center gap-2">
        <Link href={`/${r.full_name}`} className="truncate text-[14.5px] font-semibold tracking-[-0.02em] hover:text-accent">
          {r.name}
        </Link>
        <VisibilityBadge visibility={r.visibility} />
      </p>
      <p className="mt-1.5 line-clamp-2 min-h-[2lh] text-[13px] leading-relaxed text-muted">{r.description ?? ""}</p>
      <div className="mt-3 flex items-end justify-between gap-3">
        <Facts repo={r} lang={lang} now={now} />
        {r.stats.merges_daily && r.stats.merges_daily.length > 1 && (
          <span className="shrink-0 text-fg">
            <Sparkline values={r.stats.merges_daily} width={80} height={22} />
          </span>
        )}
      </div>
    </li>
  );
}

function Facts({ repo: r, lang, now }: { repo: Repo; lang: string | null; now: number }) {
  return (
    <p className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-1 text-[12px] text-subtle">
      {lang && (
        <span className="flex items-center gap-1.5">
          <span className="size-2 rounded-full bg-fg/80" />
          {lang}
        </span>
      )}
      <span className="flex items-center gap-1" title="Merges today">
        <GitMerge className="size-3.5" />
        <span className="font-mono tabular-nums">{formatCount(r.stats.merges_today)}</span>
      </span>
      <span>updated {ago(r.updated_at, now)}</span>
    </p>
  );
}

const TYPES: { value: RepoType; label: string }[] = [
  { value: "all", label: "All" },
  { value: "public", label: "Public" },
  { value: "private", label: "Private" },
  { value: "mirrors", label: "Mirrors" },
];
const SORTS: { value: RepoSort; label: string }[] = [
  { value: "updated", label: "Last updated" },
  { value: "name", label: "Name" },
  { value: "merges", label: "Merges today" },
];

const select =
  "h-8 rounded-md border border-line bg-panel px-2 text-[13px] text-fg outline-none transition-colors duration-150 hover:border-line-2 focus-visible:border-accent";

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
      <div className="flex flex-col gap-2 border-b border-line pb-4 sm:flex-row sm:items-center">
        <label className="relative min-w-0 flex-1">
          <span className="sr-only">Find a repository</span>
          <Search className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-subtle" />
          <input
            type="search"
            value={q}
            onChange={(e) => setQ(e.target.value)}
            placeholder="Find a repository…"
            className="h-8 w-full rounded-md border border-line bg-panel pr-2 pl-8 text-[13px] text-fg outline-none placeholder:text-subtle hover:border-line-2 focus-visible:border-accent"
          />
        </label>
        <div className="flex flex-wrap gap-2">
          <select aria-label="Type" className={select} value={filter.type} onChange={(e) => go({ ...filter, type: e.target.value as RepoType })}>
            {showTypes.map((t) => (
              <option key={t.value} value={t.value}>
                {t.value === "all" ? "Type: all" : t.label}
              </option>
            ))}
          </select>
          <select aria-label="Language" className={select} value={filter.language} onChange={(e) => go({ ...filter, language: e.target.value })}>
            <option value="">Language: all</option>
            {[...new Set([...languages, ...(filter.language ? [filter.language] : [])])].map((l) => (
              <option key={l} value={l}>
                {l}
              </option>
            ))}
          </select>
          <select aria-label="Sort" className={select} value={filter.sort} onChange={(e) => go({ ...filter, sort: e.target.value as RepoSort })}>
            {SORTS.map((s) => (
              <option key={s.value} value={s.value}>
                {s.value === "updated" ? "Sort: last updated" : s.label}
              </option>
            ))}
          </select>
        </div>
      </div>
      {filtered && (
        <p className="flex flex-wrap items-center gap-x-3 border-b border-line py-3 text-[13px] text-muted">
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
        <Empty>{filtered ? "No repository matches." : "No repositories here yet."}</Empty>
      ) : (
        <ul>
          {shown.map((r) => (
            <li key={r.id} className="flex items-center gap-6 border-b border-line py-5">
              <div className="min-w-0 flex-1">
                <p className="flex min-w-0 items-center gap-2">
                  <Link href={`/${r.full_name}`} className="truncate text-[16px] font-semibold tracking-[-0.03em] hover:text-accent">
                    {r.name}
                  </Link>
                  <VisibilityBadge visibility={r.visibility} />
                </p>
                {r.description && <p className="mt-1 line-clamp-2 text-[13px] leading-relaxed text-muted">{r.description}</p>}
                <div className="mt-2">
                  <Facts repo={r} lang={mainLanguage(r)} now={now} />
                </div>
              </div>
              {r.stats.merges_daily && r.stats.merges_daily.length > 1 && (
                <div className="hidden shrink-0 text-fg sm:block">
                  <Sparkline values={r.stats.merges_daily} />
                </div>
              )}
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

export function Empty({ children }: { children: ReactNode }) {
  return <p className="rounded-xl border border-dashed border-line px-6 py-12 text-center text-[13px] text-subtle">{children}</p>;
}
