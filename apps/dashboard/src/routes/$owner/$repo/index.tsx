import { createFileRoute, useRouter } from "@tanstack/react-router";
import { useEffect } from "react";
import { About, HomeFiles, LatestRelease, RAIL_H2, RepoLanguages } from "@/components/repo/home";
import { LatestLandings, LivePanel } from "@/components/repo/live";
import { Sparkline } from "@/components/repo/meta";
import { RepoPackages } from "@/components/repo/packages";
import { QuickStart } from "@/components/repo/quick-start";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { codeApi, type ChangesetSummary, type Release, type Repo } from "@/lib/code-api";
import { repoHead } from "@/lib/code-meta";
import { or404 } from "@/lib/public-pages";
import { stepOf, wentPublic } from "@/lib/repo-in-project";
import { formatCount } from "@/lib/format-count";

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
  // What's opened from here is public too, wherever the repository was opened before.
  // Once, as it comes: on the way to another page the location is that one's already.
  const router = useRouter();
  useEffect(() => wentPublic(r.full_name, stepOf(router.state.location)), [r.full_name, router]);

  if (!home) {
    return (
      <div className="mx-auto max-w-3xl">
        <QuickStart repo={r} apiUrl={codeApi.url(r.full_name)} />
      </div>
    );
  }

  return (
    <div className="grid gap-x-12 gap-y-10 xl:grid-cols-[minmax(0,1fr)_20rem]">
      <HomeFiles repo={r} dir={home.dir} />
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
  return (
    <aside className="min-w-0 space-y-9 text-[13px]">
      <About repo={repo} />
      <LatestRelease repo={repo} release={release} now={now} />
      <RepoPackages repo={repo} />
      <section>
        <h2 className={RAIL_H2}>Live</h2>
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
      <RepoLanguages repo={repo} />
      <section>
        <h2 className={`${RAIL_H2} mb-3`}>Latest landings</h2>
        <LatestLandings repo={repo.full_name} initial={landings} now={now} />
      </section>
    </aside>
  );
}
