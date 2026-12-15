import { createFileRoute } from "@tanstack/react-router";
import { FileEdit, type EditMode } from "@/components/repo/file-edit";
import { repoHead } from "@/lib/code-meta";

const MODES = ["new", "delete", "upload"] as const;

/**
 * A file edited in the browser (GitHub's `/edit/<branch>/<path>`); `?delete=1`: deleted; `?new=1`:
 * a new file made in that folder; `?upload=1`: files uploaded to it.
 */
export const Route = createFileRoute("/$owner/$repo/edit/$rev/$")({
  validateSearch: (s: Record<string, unknown>): { mode?: EditMode } => {
    const m = MODES.find((k) => s[k] === "1" || s[k] === 1);
    return m ? { mode: m } : {};
  },
  head: ({ match, params: { _splat: path } }) => repoHead(match, `${match.search.mode === "delete" ? "Deleting" : "Editing"} ${path || "a new file"}`),
  component: EditPage,
});

function EditPage() {
  const { repo } = Route.useRouteContext();
  const { rev, _splat: path = "" } = Route.useParams();
  return <FileEdit repo={repo} rev={rev} path={path.replace(/\/$/, "")} mode={Route.useSearch().mode ?? "edit"} />;
}
