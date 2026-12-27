import { createFileRoute, useNavigate } from "@tanstack/react-router";
import { RunPage } from "@/components/code/ci-run-page";
import { runHref } from "@/components/repo/paths";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { repoHead } from "@/lib/code-meta";
import { or404 } from "@/lib/public-pages";
import { canChange, useViewer } from "@/lib/viewer";

/** One CI run: its record and its whole log, followed live while it goes. */
export const Route = createFileRoute("/$owner/$repo/ci/$number")({
  loader: async ({ context: { repo }, params: { number } }) => {
    const data = await import("@/lib/repo-data");
    const { run, now } = await data.run(repo, number);
    return { run: or404(run), now };
  },
  head: ({ match, loaderData, params: { number } }) => repoHead(match, loaderData ? `${loaderData.run.check} · run #${number}` : `Run #${number}`),
  component: function Run() {
    const { repo } = Route.useRouteContext();
    const { run, now } = Route.useLoaderData();
    const viewer = useViewer();
    const navigate = useNavigate();
    return <RunPage initial={run} now={now} writer={canChange(viewer, repo)} onRerun={(r) => navigate({ href: runHref(repo.full_name, r.number) })} />;
  },
  pendingComponent: () => <TableSkeleton rows={12} />,
});
