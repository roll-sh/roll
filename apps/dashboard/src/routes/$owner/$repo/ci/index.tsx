import { createFileRoute } from "@tanstack/react-router";
import { RunsTab } from "@/components/code/ci-tab";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { runFilter } from "@/lib/ci-runs";
import { repoHead } from "@/lib/code-meta";

const KEYS = ["check", "status", "stage", "change", "before"] as const;

/** roll CI: the repo's runs and decisions, newest first, filtered and paged through the URL. */
export const Route = createFileRoute("/$owner/$repo/ci/")({
  // The filter as written; it's read (unknown values dropped) where the runs are asked for.
  loaderDeps: ({ search }) => Object.fromEntries(KEYS.map((k) => [k, typeof (search as Record<string, unknown>)[k] === "string" ? String((search as Record<string, unknown>)[k]) : undefined])),
  loader: async ({ context: { repo }, deps }) => {
    const [data, ci] = await Promise.all([import("@/lib/repo-data"), import("@/lib/ci-runs")]);
    return data.runs(repo, ci.runFilter(deps));
  },
  head: ({ match }) => repoHead(match, "CI"),
  component: function Ci() {
    const repo = Route.useRouteContext().repo.full_name;
    const filter = runFilter(Route.useLoaderDeps());
    const { list, checks, counters, green, now } = Route.useLoaderData();
    return <RunsTab repo={repo} list={list} checks={checks} counters={counters} green={green} filter={filter} now={now} />;
  },
  pendingComponent: () => <TableSkeleton rows={10} />,
});
