import { createFileRoute, Outlet, useLocation } from "@tanstack/react-router";
import { ProjectPage } from "@/components/workspace/project-page";
import { cardAsks, cardIn, projectAsks } from "@/lib/first-asks";
import { pageHead } from "@/lib/head";
import { prefetchVia } from "@/lib/prefetch";
import { prefetchOnce } from "@/lib/roll-api";

/** A project: its canvas here, its other views (Previews) as child routes under the same header. */
export const Route = createFileRoute("/dashboard/projects/$id")({
  head: () => pageHead({ title: "Project" }),
  // A card is opened and closed on the page as it stands: that starts nothing here.
  shouldReload: ({ cause }) => cause !== "stay",
  loader: ({ params, location }) => {
    const [kind, ref] = cardIn(location.searchStr, params.id);
    // Its other views read the whole workspace.
    if (import.meta.env.SSR) return /\/projects\/[^/]+\/?$/.test(location.pathname) ? prefetchOnce(...projectAsks(params.id), ...cardAsks(kind, ref)) : undefined;
    if (cardAsks(kind, ref).length) return prefetchVia(() => import("@/components/resource/page"), (m) => m.linked(kind, ref));
  },
  component: Page,
});

function Page() {
  const { id } = Route.useParams();
  const tab = useLocation({
    select: (l) =>
      /\/previews\/?$/.test(l.pathname) ? "previews" : /\/logs\/?$/.test(l.pathname) ? "logs" : /\/metrics\/?$/.test(l.pathname) ? "metrics" : /\/members\/?$/.test(l.pathname) ? "members" : "canvas",
  });
  return (
    <ProjectPage id={id} tab={tab}>
      <Outlet />
    </ProjectPage>
  );
}
