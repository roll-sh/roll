import { createFileRoute } from "@tanstack/react-router";
import { RunsTab } from "@/components/code/ci-tab";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { repoHead } from "@/lib/code-meta";
import { runFilter } from "@/lib/ci-runs";

/** roll CI: the repo's runs and decisions, newest first, filtered and paged through the URL. */
export const Route = createFileRoute("/$owner/$repo/ci/")({
  loaderDeps: ({ search }) => runFilter(search as Record<string, unknown>),
  loader: async ({ context: { repo }, deps }) => {
    const data = await import("@/lib/repo-data");
    return data.runs(repo, deps);
  },
  head: ({ match }) => repoHead(match, "CI"),
  component: function Ci() {
    const repo = Route.useRouteContext().repo.full_name;
    const filter = Route.useLoaderDeps();
    const { list, checks, now } = Route.useLoaderData();
    return <RunsTab repo={repo} list={list} checks={checks} filter={filter} now={now} />;
  },
  pendingComponent: () => <TableSkeleton rows={10} />,
});
