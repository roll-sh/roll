import { createFileRoute, Outlet, useLocation, useMatches } from "@tanstack/react-router";
import { Suspense } from "react";
import { ConfirmHost } from "@/components/confirm-dialog";
import { NoticeHost } from "@/components/notice-host";
import { onDemand } from "@/components/on-demand";
import { FilesWorkspace } from "@/components/repo/files-shell";
import { FinderButton, RepoKeys } from "@/components/repo/finder";
import { RepoLive } from "@/components/repo/live";
import { PAGE, PublicShell } from "@/components/repo/public-header";
import { ImportNote, RepoBar, RepoCrumb } from "@/components/repo/repo-header";
import { cardHref } from "@/components/resource/hrefs";
import { ownerOr404, repoOr404 } from "@/lib/public-pages";
import { homeOf, projectOf, stepOf } from "@/lib/repo-in-project";

const RepoInProject = onDemand(() => import("@/components/resource/repo/frame").then((m) => m.RepoInProject));

/**
 * Every repo page, for everyone: the public frame (for someone signed in, a sheet over their dashboard), whose header names the
 * repo and holds its tabs, live numbers and actions, and the repo keys. The repo is looked up before any page under it loads,
 * as the viewer: anonymously on the server, and with their session in a signed-in browser, so a
 * private repo they can read is here and stays a 404 for everyone else. A renamed repo is a 308.
 * For somebody who opened it from a project's canvas the same pages stand in the dashboard instead,
 * beside the repository's places (lib/repo-in-project.ts), and Back from its public front page leads there again.
 * The pages read it from the route context. A file's and a folder's pages sit in the files
 * workspace (the tree beside them), which is here so it stays while the page inside it changes.
 */
export const Route = createFileRoute("/$owner/$repo")({
  beforeLoad: async ({ params, location }) => {
    ownerOr404(params.owner);
    const { findRepo } = await import("@/lib/repo-data");
    const found = await findRepo(params.owner, params.repo);
    const repo = repoOr404(found, location.pathname, location.searchStr);
    return { repo, from: projectOf(repo.full_name, location.pathname, stepOf(location)), home: homeOf(repo.full_name) };
  },
  component: RepoFrame,
  pendingComponent: RepoFallback,
});

/** The files workspace's routes, and whether each reads a folder. */
const FILES: Record<string, boolean> = { "/$owner/$repo/blob/$rev/$": false, "/$owner/$repo/tree/$rev/$": true };

function RepoFrame() {
  const { repo: r, from, home } = Route.useRouteContext();
  // What the page inside is reading, when it's a file or a folder: `dir`, the ref and the path, as one string.
  const reading = useMatches({
    select: (ms) => {
      const m = ms[ms.length - 1];
      const dir = FILES[m.routeId];
      const at = m.params as { rev?: string; _splat?: string };
      // The changeset the page read the ref as: the tree lists at it, so a landing is never stale.
      const data = m.loaderData as { changeset?: string | null; tree?: { changeset?: string } } | undefined;
      const cs = data?.changeset ?? data?.tree?.changeset ?? "";
      return dir === undefined || !at.rev ? null : `${dir ? "d" : "f"}\n${at.rev}\n${at._splat ?? ""}\n${cs}`;
    },
  });
  const [kind, rev, path, cs] = reading?.split("\n") ?? [];
  const page = reading !== null ? (
    <FilesWorkspace repo={r} rev={rev} at={cs || undefined} path={path} dir={kind === "d"}>
      <Outlet />
    </FilesWorkspace>
  ) : (
    <Outlet />
  );
  return (
    <RepoKeys repo={r.full_name} defaultRev={r.default_branch} inside={!!from}>
      <RepoLive
        repo={r.full_name}
        mergesToday={r.stats.merges_today}
        rate={r.stats.merges_per_s}
        queueDepth={r.land_policy === "post_merge" ? null : r.stats.queue_depth}
        queueBatch={r.stats.queue_batch ?? 0}
      >
        {from ? (
          <Suspense fallback={null}>
            <RepoInProject from={from} repo={r} files={reading !== null} note={<ImportNote repo={r} />}>
              {page}
            </RepoInProject>
          </Suspense>
        ) : (
          <PublicShell repo back={home && { name: home.name || "Dashboard", href: cardHref(home.id, `repo:${home.card}`) }} crumb={<RepoCrumb repo={r} />} search={<FinderButton />} tabs={<RepoBar repo={r} />} flush={reading !== null}>
            {/* roll's own "Are you sure?" for every repo page's deletes, closes and resets (the browser's box otherwise). */}
            <ConfirmHost />
            <NoticeHost />
            <ImportNote repo={r} />
            {reading !== null ? page : <main className={`${PAGE} py-8 print:pb-0`}>{page}</main>}
          </PublicShell>
        )}
      </RepoLive>
    </RepoKeys>
  );
}

/** The frame's shape while the repo is looked up: no shift when it arrives. */
function RepoFallback() {
  const { owner, repo } = Route.useParams();
  const from = useLocation({ select: (l) => projectOf(`${owner}/${repo}`, l.pathname, stepOf(l)) });
  const loading = (
    <p className="text-[13px] text-subtle">
      <span className="shimmer">Loading repository…</span>
    </p>
  );
  if (from)
    return (
      <Suspense fallback={null}>
        <RepoInProject from={from}>{loading}</RepoInProject>
      </Suspense>
    );
  return (
    <PublicShell
      repo
      crumb={<span className="h-4 w-40 rounded bg-panel-2" />}
      tabs={
        <div className="flex gap-5 pb-3.5">
          {[52, 68, 68, 48, 56].map((w, i) => (
            <div key={i} className="h-4 rounded bg-panel-2/70" style={{ width: w }} />
          ))}
        </div>
      }
    >
      <main className={`${PAGE} py-8`}>{loading}</main>
    </PublicShell>
  );
}
