import { createFileRoute } from "@tanstack/react-router";
import { GitBranch, Link2, Tag } from "lucide-react";
import { GitHubMark } from "@/components/code/github-mark";
import { Link } from "@/components/link";
import { Portrait } from "@/components/repo/avatar";
import { LatestLandings, LivePanel } from "@/components/repo/live";
import { Topic } from "@/components/owner/topic";
import { Languages, Sparkline } from "@/components/repo/meta";
import { RepoPackages } from "@/components/repo/packages";
import { QuickStart } from "@/components/repo/quick-start";
import { newReleaseHref, releaseHref, releasesHref } from "@/components/repo/paths";
import { RefPicker } from "@/components/repo/ref-picker";
import { EditLink } from "@/components/repo/edit-links";
import { Directory } from "@/components/repo/sections";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { codeApi, type ChangesetSummary, type Release, type Repo } from "@/lib/code-api";
import { repoHead } from "@/lib/code-meta";
import { or404 } from "@/lib/public-pages";
import { formatCount } from "@/lib/format-count";
import { ago, formatDate } from "@/lib/time";
import { canChange, useViewer } from "@/lib/viewer";

export const Route = createFileRoute("/$owner/$repo/")({
  loader: async ({ context: { repo } }) => {
    if (!repo.head) return null;
    const data = await import("@/lib/repo-data");
    const { dir, landings, release } = await data.home(repo, repo.default_branch);
    return { dir: or404(dir), landings, release };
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
          <EditLink repo={r.full_name} rev={r.default_branch} path="" mode="new" className="ml-auto flex min-h-6 items-center gap-1.5 text-[13px] text-muted hover:text-fg" />
        </div>
        <Directory repo={r} rev={r.default_branch} path="" data={home.dir} />
      </div>
      <Rail repo={r} landings={home.landings} release={home.release} now={home.dir.now} />
    </div>
  );
}

function Rail({ repo, landings, release, now }: { repo: Repo; landings: ChangesetSummary[]; release: Release | null; now: number }) {
  const s = repo.stats;
  const stats = [
    ["Changesets", formatCount(s.changesets)],
    ["Contributors", formatCount(s.contributors)],
    ["Open pull requests", formatCount(s.open_changes)],
    ["Open issues", formatCount(s.open_work)],
  ] as const;
  const h2 = "text-[13px] font-semibold tracking-[-0.01em]";
  const viewer = useViewer();
  return (
    <aside className="min-w-0 space-y-9 text-[13px]">
      <section>
        <h2 className={h2}>About</h2>
        {/* Whose it is: the header names them, their picture is here. */}
        <Link href={`/${repo.owner}`} className="mt-3 flex w-fit max-w-full items-center gap-2.5 text-[14px] font-medium transition-colors duration-150 hover:text-accent">
          <Portrait name={repo.owner} size={28} org={repo.owner_kind === "org"} />
          <span className="truncate">{repo.owner}</span>
        </Link>
        <p className="mt-3 text-[14px] leading-relaxed text-muted">{repo.description ?? <span className="text-subtle">No description.</span>}</p>
        {(repo.topics?.length ?? 0) > 0 && (
          <div className="mt-3 flex flex-wrap gap-1.5">
            {repo.topics?.map((t) => (
              <Topic key={t} owner={repo.owner} topic={t} />
            ))}
          </div>
        )}
        <div className="mt-3 flex items-center gap-1.5 font-mono text-[11.5px] text-subtle">
          {repo.remote?.kind === "github" ? <GitHubMark className="size-3.5 shrink-0" /> : <Link2 className="size-3.5 shrink-0" />}
          {repo.remote ? (
            <a href={repo.remote.web_url} target="_blank" rel="noreferrer" className="truncate text-accent hover:underline">
              {repo.remote.web_url.replace(/^https?:\/\//, "")}
            </a>
          ) : (
            <span>native on roll · since {formatDate(repo.created_at)}</span>
          )}
        </div>
      </section>
      <section>
        <h2 className={h2}>
          <Link href={releasesHref(repo.full_name)} className="hover:text-accent">
            Releases
          </Link>
        </h2>
        {release ? (
          <Link href={releaseHref(repo.full_name, release.tag)} className="group mt-2 flex items-start gap-2">
            <Tag className="mt-0.5 size-4 shrink-0 text-muted" strokeWidth={1.5} />
            <span className="min-w-0">
              <span className="flex items-center gap-2">
                <span className="truncate font-medium group-hover:underline">{release.name}</span>
                <span className="shrink-0 rounded-full border border-line-2 px-2 py-px text-[11px]">Latest</span>
              </span>
              <span className="text-[12px] text-subtle">{ago(release.published_at ?? release.created_at, now)}</span>
            </span>
          </Link>
        ) : (
          <p className="mt-2 text-subtle">
            No releases published.{" "}
            {canChange(viewer, repo) && (
              <Link href={newReleaseHref(repo.full_name)} className="text-accent hover:underline">
                Create one
              </Link>
            )}
          </p>
        )}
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
          <div className="mt-3 text-(--family-data)">
            <Sparkline filled values={s.merges_daily} width={300} height={40} />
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
