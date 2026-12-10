import { createFileRoute, useLocation, useNavigate } from "@tanstack/react-router";
import { resolveFrom, reviewPageFrom, useFeedback } from "@/components/workspace/preview-feedback";
import { ProjectPreviews } from "@/components/workspace/previews";
import { pageHead } from "@/lib/head";
import { SHOW_LABEL, type PreviewShow } from "@/lib/preview-filter";
import { prefetch, prefetchOnce } from "@/lib/roll-api";
import { useWorkspace } from "@/lib/workspace-store";

/** A project's previews (docs/previews.md); `?preview=pv_…` opens one, `&go=<service>` sends
 * the browser on to that service with its link (how a private preview's 401 page lets a signed-in
 * person in), `&fb_draft=` is a note from the preview page's feedback button to post (its draft
 * on roll; `&fb_note=…` where the preview keeps none), `&fb_page=` the page its Review asks to
 * accept, `?view=notes` opens on the project's open notes, `?show=you` on the previews that need someone, and `?session=pvs_…&of=pv_…&at=` a kept
 * session's player at a moment (its link: only those who read the preview's notes see it). */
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
  const { preview, go, view, show, session, of, at } = Route.useSearch() as { preview?: string; go?: string; view?: string; show?: string; session?: string; of?: string; at?: string | number };
  const query = useLocation({ select: (l) => l.searchStr });
  const navigate = useNavigate();
  const ws = useWorkspace();
  const { feedback } = useFeedback(preview || undefined, query);
  const project = ws.projects.find((p) => p.id === id);
  if (!project) return null;
  const moment = Number(at);
  // Only ids shaped as roll makes them: an address someone was sent names the session.
  const linked = session && of && /^pvs_[A-Za-z0-9]{1,64}$/.test(String(session)) && /^pv_[A-Za-z0-9]{1,64}$/.test(String(of)) ? { session: String(session), of: String(of), at: at !== undefined && Number.isFinite(moment) ? moment : undefined } : undefined;
  return (
    <ProjectPreviews
      key={project.id}
      project={project}
      inventory={ws.inventory}
      open={preview || undefined}
      go={go || undefined}
      notes={view === "notes"}
      show={show && Object.hasOwn(SHOW_LABEL, show) ? (show as PreviewShow) : undefined}
      feedback={feedback}
      resolve={resolveFrom(query)}
      reviewPage={reviewPageFrom(query)}
      onFeedbackPosted={() => void navigate({ to: ".", search: { preview, ...(view ? { view } : {}) }, replace: true })}
      session={linked}
      onSessionClosed={() => void navigate({ to: ".", search: { ...(preview ? { preview } : {}), ...(view ? { view } : {}) }, replace: true })}
    />
  );
}
