import { createFileRoute, Outlet } from "@tanstack/react-router";
import { FinderButton, RepoKeys } from "@/components/repo/finder";
import { RepoLive } from "@/components/repo/live";
import { PAGE, PublicShell } from "@/components/repo/public-header";
import { RepoCrumb, RepoHeader } from "@/components/repo/repo-header";
import { ownerOr404, repoOr404 } from "@/lib/public-pages";

/**
 * Every repo page, for everyone: the roll.sh frame (no dashboard sidebar), the repo header with
 * its live strip and tabs, and the repo keys. The repo is looked up before any page under it loads,
 * as the viewer: anonymously on the server, and with their session in a signed-in browser, so a
 * private repo they can read is here and stays a 404 for everyone else. A renamed repo is a 308.
 * The pages read it from the route context.
 */
export const Route = createFileRoute("/$owner/$repo")({
  beforeLoad: async ({ params, location }) => {
    ownerOr404(params.owner);
    const { findRepo } = await import("@/lib/repo-data");
    const found = await findRepo(params.owner, params.repo);
    return { repo: repoOr404(found, location.pathname, location.searchStr) };
  },
  component: RepoFrame,
  pendingComponent: RepoFallback,
});

function RepoFrame() {
  const { repo: r } = Route.useRouteContext();
  return (
    <RepoKeys repo={r.full_name} defaultRev={r.default_branch}>
      <PublicShell crumb={<RepoCrumb repo={r} />} search={<FinderButton />}>
        <RepoLive
          repo={r.full_name}
          mergesToday={r.stats.merges_today}
          rate={r.stats.merges_per_s}
          queueDepth={r.land_policy === "post_merge" ? null : r.stats.queue_depth}
          queueBatch={r.stats.queue_batch ?? 0}
        >
          <RepoHeader repo={r} />
          <main className={`${PAGE} py-8`}>
            <Outlet />
          </main>
        </RepoLive>
      </PublicShell>
    </RepoKeys>
  );
}

/** The frame's shape while the repo is looked up: no shift when it arrives. */
function RepoFallback() {
  return (
    <PublicShell>
      <div className="border-b border-line">
        <div className={`${PAGE} pt-7`}>
          <div className="h-7 w-56 rounded-md bg-panel-2" />
          <div className="mt-4 h-4 w-80 max-w-full rounded-md bg-panel-2/70" />
          <div className="mt-6 flex gap-4 pb-3">
            {[56, 72, 72, 52, 60].map((w, i) => (
              <div key={i} className="h-4 rounded bg-panel-2/70" style={{ width: w }} />
            ))}
          </div>
        </div>
      </div>
      <main className={`${PAGE} py-8`}>
        <p className="text-[13px] text-subtle">
          <span className="shimmer">Loading repository…</span>
        </p>
      </main>
    </PublicShell>
  );
}
