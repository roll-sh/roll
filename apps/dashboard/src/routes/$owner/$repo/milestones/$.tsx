import { createFileRoute, notFound, useNavigate } from "@tanstack/react-router";
import { MilestoneForm, MilestonesList, MilestoneView } from "@/components/code/milestones";
import { milestoneHref, milestonesHref } from "@/components/repo/paths";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { repoHead } from "@/lib/code-meta";
import { canChange, useViewer } from "@/lib/viewer";

/**
 * A repo's milestones (GitHub's addresses): `/milestones` the open ones (`?state=closed` the
 * closed), `/milestones/{number}` one with its issues and pull requests (`?edit=1` its writers'
 * form), `/milestones/new` a new one. Read in the browser, as the viewer.
 */
export const Route = createFileRoute("/$owner/$repo/milestones/$")({
  validateSearch: (s: Record<string, unknown>): { state?: "closed"; edit?: true } => ({
    ...(s.state === "closed" ? { state: "closed" as const } : {}),
    ...(s.edit === 1 || s.edit === "1" || s.edit === true ? { edit: true as const } : {}),
  }),
  beforeLoad: ({ params: { _splat } }) => {
    const rest = (_splat ?? "").replace(/\/$/, "");
    if (rest && rest !== "new" && !/^\d+$/.test(rest)) throw notFound();
  },
  head: ({ match }) => repoHead(match, "Milestones"),
  component: function MilestonesPage() {
    const { repo } = Route.useRouteContext();
    const { _splat } = Route.useParams();
    const { state, edit } = Route.useSearch();
    const navigate = useNavigate();
    const writer = canChange(useViewer(), repo);
    const full = repo.full_name;
    const rest = (_splat ?? "").replace(/\/$/, "");
    if (!rest) return <MilestonesList repo={full} closed={state === "closed"} writer={writer} />;
    if (rest === "new") {
      return (
        <div className="mx-auto max-w-3xl space-y-4">
          <h1 className="text-[20px] font-semibold tracking-[-0.04em]">New milestone</h1>
          {writer ? (
            <MilestoneForm repo={full} onCancel={() => void navigate({ href: milestonesHref(full) })} onSaved={(m) => void navigate({ href: milestoneHref(full, m.number) })} />
          ) : (
            <p className="text-[13.5px] text-muted">Milestones are made by the people who write to {repo.name}.</p>
          )}
        </div>
      );
    }
    const number = Number(rest);
    return (
      <MilestoneView
        key={number}
        repo={full}
        number={number}
        writer={writer}
        editing={!!edit}
        onEdit={(on) => void navigate({ href: on ? `${milestoneHref(full, number)}?edit=1` : milestoneHref(full, number), replace: true })}
      />
    );
  },
  pendingComponent: () => <TableSkeleton rows={6} />,
});
