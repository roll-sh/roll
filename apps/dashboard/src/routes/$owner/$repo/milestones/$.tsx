import { createFileRoute } from "@tanstack/react-router";
import { MilestonesPage } from "@/components/code/milestones";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { repoHead } from "@/lib/code-meta";

/**
 * A repo's milestones (GitHub's addresses): `/milestones` the open ones (`?state=closed` the
 * closed), `/milestones/{number}` one with its issues and pull requests (`?edit=1` its writers'
 * form), `/milestones/new` a new one. Read in the browser, as the viewer; the address and the
 * search are read in the page (split from the entry every page loads), not here.
 */
export const Route = createFileRoute("/$owner/$repo/milestones/$")({
  head: ({ match }) => repoHead(match, "Milestones"),
  component: function Milestones() {
    const { repo } = Route.useRouteContext();
    const { _splat } = Route.useParams();
    return <MilestonesPage repo={repo} rest={(_splat ?? "").replace(/\/$/, "")} />;
  },
  pendingComponent: () => <TableSkeleton rows={6} />,
});
