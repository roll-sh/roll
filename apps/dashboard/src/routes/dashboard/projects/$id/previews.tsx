import { createFileRoute, useLocation, useNavigate } from "@tanstack/react-router";
import { resolveFrom, reviewPageFrom, useFeedback } from "@/components/workspace/preview-feedback";
import { ProjectPreviews } from "@/components/workspace/previews";
import { pageHead } from "@/lib/head";
import { prefetch, prefetchOnce } from "@/lib/roll-api";
import { useWorkspace } from "@/lib/workspace-store";

/** A project's previews (docs/previews.md); `?preview=pv_…` opens one, `&go=<service>` sends
 * the browser on to that service with its link (how a private preview's 401 page lets a signed-in
 * person in), `&fb_draft=` is a note from the preview page's feedback button to post (its draft
 * on roll; `&fb_note=…` where the preview keeps none), `&fb_page=` the page its Review asks to
 * accept, and `?view=notes` opens on the project's open notes. */
export const Route = createFileRoute("/dashboard/projects/$id/previews")({
  head: () => pageHead({ title: "Previews" }),
  loader: ({ params }) => {
    prefetch(`/v1/previews?project=${encodeURIComponent(params.id)}`);
    prefetchOnce(`/v1/previews/projects/${encodeURIComponent(params.id)}/settings`);
  },
  component: Page,
});

function Page() {
  const { id } = Route.useParams();
  const { preview, go, view } = Route.useSearch() as { preview?: string; go?: string; view?: string };
  const query = useLocation({ select: (l) => l.searchStr });
  const navigate = useNavigate();
  const ws = useWorkspace();
  const { feedback } = useFeedback(preview || undefined, query);
  const project = ws.projects.find((p) => p.id === id);
  if (!project) return null;
  return (
    <ProjectPreviews
      key={project.id}
      project={project}
      inventory={ws.inventory}
      open={preview || undefined}
      go={go || undefined}
      notes={view === "notes"}
      feedback={feedback}
      resolve={resolveFrom(query)}
      reviewPage={reviewPageFrom(query)}
      onFeedbackPosted={() => void navigate({ to: ".", search: { preview, ...(view ? { view } : {}) }, replace: true })}
    />
  );
}
