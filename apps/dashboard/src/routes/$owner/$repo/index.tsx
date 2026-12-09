import { createFileRoute } from "@tanstack/react-router";
import { GitBranch, Link2 } from "lucide-react";
import { Link } from "@/components/link";
import { LatestLandings, LivePanel } from "@/components/repo/live";
import { Topic } from "@/components/owner/owner-repos";
import { Languages, Sparkline } from "@/components/repo/meta";
import { RepoPackages } from "@/components/repo/packages";
import { QuickStart } from "@/components/repo/quick-start";
import { RefPicker } from "@/components/repo/ref-picker";
import { Directory } from "@/components/repo/sections";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { codeApi, type ChangesetSummary, type Repo } from "@/lib/code-api";
import { repoHead } from "@/lib/code-meta";
import { or404 } from "@/lib/public-pages";
import { formatCount } from "@/lib/redis-api";
import { formatDate } from "@/lib/time";

export const Route = createFileRoute("/$owner/$repo/")({
  loader: async ({ context: { repo } }) => {
    if (!repo.head) return null;
    const data = await import("@/lib/repo-data");
    const { dir, landings } = await data.home(repo, repo.default_branch);
    return { dir: or404(dir), landings };
  },
  head: ({ match }) => repoHead(match),
  component: RepoHome,
  pendingComponent: () => <TableSkeleton />,
});

/** A repo's home: files and README on the left; about, languages, activity and the live numbers on the right. */
function RepoHome() {
  const { repo: r } = Route.useRouteContext();
  const home = Route.useLoaderData();

  if (!home) {
    return (
      <div className="mx-auto max-w-3xl">
        <QuickStart repo={r} apiUrl={codeApi.url(r.full_name)} />
      </div>
    );
  }

  return (
    <div className="grid gap-x-12 gap-y-10 xl:grid-cols-[minmax(0,1fr)_20rem]">
      <div className="min-w-0 space-y-4">
        <div className="flex flex-wrap items-center gap-3">
          <RefPicker repo={r.full_name} rev={r.default_branch} kind="tree" defaultBranch={r.default_branch} />
          <Link href={`/${r.full_name}/commits/${encodeURIComponent(r.default_branch)}`} className="flex min-h-6 items-center gap-1.5 text-[13px] text-muted hover:text-fg">
            <GitBranch className="size-4" />
            <span className="font-mono tabular-nums">{formatCount(r.stats.changesets)}</span> changesets
          </Link>
        </div>
        <Directory repo={r} rev={r.default_branch} path="" data={home.dir} />
      </div>
      <Rail repo={r} landings={home.landings} now={home.dir.now} />
    </div>
  );
}

function Rail({ repo, landings, now }: { repo: Repo; landings: ChangesetSummary[]; now: number }) {
  const s = repo.stats;
  const stats = [
    ["Changesets", formatCount(s.changesets)],
    ["Contributors", formatCount(s.contributors)],
    ["Open pull requests", formatCount(s.open_changes)],
    ["Open issues", formatCount(s.open_work)],
  ] as const;
  const h2 = "text-[13px] font-semibold tracking-[-0.01em]";
  return (
    <aside className="min-w-0 space-y-9 text-[13px]">
      <section>
        <h2 className={h2}>About</h2>
        <p className="mt-2 text-[14px] leading-relaxed text-muted">{repo.description ?? <span className="text-subtle">No description.</span>}</p>
        {(repo.topics?.length ?? 0) > 0 && (
          <div className="mt-3 flex flex-wrap gap-1.5">
            {repo.topics?.map((t) => (
              <Topic key={t} owner={repo.owner} topic={t} />
            ))}
          </div>
        )}
        <p className="mt-3 flex items-center gap-1.5 font-mono text-[11.5px] text-subtle">
          <Link2 className="size-3.5" />
          {repo.remote ? (
            <a href={repo.remote.web_url} target="_blank" rel="noreferrer" className="truncate hover:text-fg">
              {repo.remote.web_url.replace(/^https?:\/\//, "")}
            </a>
          ) : (
            <span>native on roll · since {formatDate(repo.created_at)}</span>
          )}
        </p>
      </section>
      <RepoPackages repo={repo} />
      <section>
        <h2 className={h2}>Live</h2>
        <div className="mt-2">
          <LivePanel />
        </div>
      </section>
      <section>
        <h2 className="flex items-baseline justify-between text-[13px] font-semibold tracking-[-0.01em]">
          Activity <span className="font-mono text-[11px] font-normal text-subtle">30 days</span>
        </h2>
        {s.merges_daily && s.merges_daily.length > 1 && (
          <div className="mt-3 text-fg">
            <Sparkline values={s.merges_daily} width={300} height={40} />
          </div>
        )}
        <dl className="mt-2 divide-y divide-line">
          {stats.map(([k, v]) => (
            <div key={k} className="flex items-baseline justify-between py-1.5">
              <dt className="text-muted">{k}</dt>
              <dd className="font-mono text-[12px] tabular-nums">{v}</dd>
            </div>
          ))}
        </dl>
      </section>
      {Object.keys(repo.languages).length > 0 && (
        <section>
          <h2 className={`${h2} mb-3`}>Languages</h2>
          <Languages languages={repo.languages} />
        </section>
      )}
      <section>
        <h2 className={`${h2} mb-3`}>Latest landings</h2>
        <LatestLandings repo={repo.full_name} initial={landings} now={now} />
      </section>
    </aside>
  );
}
