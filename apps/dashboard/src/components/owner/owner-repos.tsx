import { Connecting } from "@/components/ui";
import { GitMerge, Star } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { VisibilityBadge } from "@/components/code/shared";
import { Link } from "@/components/link";
import { Sparkline } from "@/components/repo/meta";
import { StarButton } from "@/components/repo/star";
import type { Repo } from "@/lib/code-api";
import { languageColor } from "@/lib/language-colors";
import { filterQuery, mainLanguage } from "@/lib/owner-page";
import { formatCount } from "@/lib/format-count";
import { ago } from "@/lib/time";

/** A topic, as a link to the repositories that carry it. */
export function Topic({ owner, topic }: { owner: string; topic: string }) {
  return (
    <Link
      href={`/${owner}${filterQuery({ q: topic, language: "", type: "all", sort: "updated" })}`}
      className="inline-flex items-center min-h-6 rounded-full bg-accent/10 px-2.5 py-0.5 text-[12px] font-medium text-accent outline-none transition-colors duration-150 hover:bg-accent/20 focus-visible:ring-2 focus-visible:ring-accent/70"
    >
      {topic}
    </Link>
  );
}

/**
 * Repositories as open rows, one under another: the name (with its owner when the list crosses
 * owners), whether the world reads it, what it is and its topics; under that its language in the
 * language's colour, its stars, a month of landings and when it last changed. At the row's end,
 * the star and the month as a line in the language's colour.
 */
export function RepoList({ repos, now, full = false }: { repos: Repo[]; now: number; full?: boolean }) {
  return (
    <ul className="border-t border-line">
      {repos.map((r) => {
        const lang = mainLanguage(r);
        const daily = r.stats.merges_daily ?? [];
        const month = daily.reduce((s, n) => s + n, 0);
        return (
          <li key={r.id} className="flex items-start gap-6 border-b border-line py-6">
            <div className="min-w-0 flex-1">
              {/* A heading, not a paragraph: an accent link in running text is underlined (globals.css). */}
              <h3 className="flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1">
                <Link
                  href={`/${r.full_name}`}
                  className="min-w-0 truncate text-[19px] leading-tight font-semibold tracking-[-0.03em] text-accent underline-offset-[3px] outline-none hover:underline focus-visible:underline"
                >
                  {full && <span className="font-normal">{r.owner}/</span>}
                  {r.name}
                </Link>
                <VisibilityBadge visibility={r.visibility} />
                {r.remote && <span className="rounded-full border border-line px-2 py-0.5 text-[11px] font-normal tracking-normal text-muted">mirror</span>}
              </h3>
              {r.description && <p className="mt-1.5 max-w-[72ch] text-[14px] leading-relaxed text-pretty text-muted">{r.description}</p>}
              {(r.topics?.length ?? 0) > 0 && (
                <div className="mt-3 flex flex-wrap gap-1.5">
                  {r.topics?.map((t) => (
                    <Topic key={t} owner={r.owner} topic={t} />
                  ))}
                </div>
              )}
              <p className="mt-3 flex flex-wrap items-center gap-x-4 gap-y-1 text-[12.5px] text-muted">
                {lang && (
                  <span className="flex items-center gap-1.5">
                    <i aria-hidden className="size-2.5 rounded-full" style={{ background: languageColor(lang) }} />
                    {lang}
                  </span>
                )}
                {(r.stars_count ?? 0) > 0 && (
                  <span className="flex items-center gap-1" title="Stars">
                    <Star className="size-3.5" />
                    <span className="font-mono tabular-nums">{formatCount(r.stars_count)}</span>
                  </span>
                )}
                {month > 0 && (
                  <span className="flex items-center gap-1" title="Landings in the last 30 days">
                    <GitMerge className="size-3.5" />
                    <span className="font-mono tabular-nums">{formatCount(month)}</span>
                  </span>
                )}
                <span>Updated {ago(r.updated_at, now)}</span>
              </p>
            </div>
            <div className="flex shrink-0 flex-col items-end gap-4">
              <StarButton repo={r} />
              {daily.length > 1 && month > 0 && (
                <span className="max-sm:hidden" style={{ color: lang ? languageColor(lang) : undefined }}>
                  <Sparkline values={daily} width={156} height={28} />
                </span>
              )}
            </div>
          </li>
        );
      })}
    </ul>
  );
}

/** The repos a person starred, newest star first: read in the browser, as the viewer. */
export function StarredRepos({ owner, now, mine }: { owner: string; now: number; mine: boolean }) {
  const [repos, setRepos] = useState<Repo[] | null>();
  useEffect(() => {
    let live = true;
    setRepos(undefined);
    void import("@/lib/repo-data")
      .then((m) => m.viewerCode().starred(owner))
      .then(
        (r) => live && setRepos(r.items),
        () => live && setRepos(null),
      );
    return () => {
      live = false;
    };
  }, [owner]);
  if (repos === undefined)
    return <Connecting shape="lines" rows={3} label="Loading starred repositories…" />;
  if (repos === null) return <Empty>Stars can't be read right now.</Empty>;
  if (repos.length === 0) return <Empty>{mine ? "Star a repository and it's kept here." : "No stars yet."}</Empty>;
  return <RepoList repos={repos} now={now} full />;
}

export function Empty({ children }: { children: ReactNode }) {
  return <p className="rounded-xl border border-dashed border-line px-6 py-12 text-center text-[13px] text-subtle">{children}</p>;
}
