import { createFileRoute, notFound } from "@tanstack/react-router";
import { QueuePage } from "@/components/repo/manage";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { repoHead } from "@/lib/code-meta";

/** The merge queue: what's waiting, the batch under test, what landed; pausing and lanes for writers. */
export const Route = createFileRoute("/$owner/$repo/queue")({
  beforeLoad: ({ context: { repo } }) => {
    // A repo that lands straight away has no queue.
    if (repo.land_policy === "post_merge") throw notFound();
  },
  head: ({ match }) => repoHead(match, "Merge queue"),
  component: function Queue() {
    const { repo } = Route.useRouteContext();
    return <QueuePage repo={repo} />;
  },
  pendingComponent: () => <TableSkeleton rows={6} />,
});
