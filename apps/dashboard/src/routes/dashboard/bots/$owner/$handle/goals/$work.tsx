import { createFileRoute } from "@tanstack/react-router";
import { GoalView } from "@/components/bots/goal-view";
import { pageHead } from "@/lib/head";

/** A lead's goal, the team view: the plan, the team summed up, and the tree of parts (docs/code/bots.md §5.7, §10.2.8). */
export const Route = createFileRoute("/dashboard/bots/$owner/$handle/goals/$work")({
  head: ({ params }) => pageHead({ title: `@${params.handle} · goal` }),
  component: function GoalRoute() {
    const { owner, handle, work } = Route.useParams();
    return <GoalView owner={owner} handle={handle} work={work} />;
  },
});
