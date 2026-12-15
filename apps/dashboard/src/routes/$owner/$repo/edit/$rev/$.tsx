import { createFileRoute } from "@tanstack/react-router";
import { FileEdit, type EditMode } from "@/components/repo/file-edit";
import { repoHead } from "@/lib/code-meta";

const MODES = ["new", "delete", "upload"] as const;

/**
 * A file edited in the browser (GitHub's `/edit/<branch>/<path>`); `?delete=1`: deleted; `?new=1`:
 * a new file made in that folder; `?upload=1`: files uploaded to it.
 */
export const Route = createFileRoute("/$owner/$repo/edit/$rev/$")({
  // The address's own key (`?new=1`): the router rebuilds the address from what this returns.
  validateSearch: (s: Record<string, unknown>): { new?: "1"; delete?: "1"; upload?: "1" } => {
    const m = MODES.find((k) => s[k] === "1" || s[k] === 1);
    return m ? { [m]: "1" } : {};
  },
  head: ({ match, params: { _splat: path } }) => {
    const s = match.search;
    return repoHead(match, s.delete ? `Deleting ${path}` : s.upload ? `Uploading to ${path || "the root"}` : s.new ? `A new file in ${path || "the root"}` : `Editing ${path}`);
  },
  component: EditPage,
});

function EditPage() {
  const { repo } = Route.useRouteContext();
  const { rev, _splat: path = "" } = Route.useParams();
  const s = Route.useSearch();
  const mode: EditMode = s.new ? "new" : s.delete ? "delete" : s.upload ? "upload" : "edit";
  const at = path.replace(/\/$/, "");
  // Another file or mode is another editor (nothing typed for one goes to the other).
  return <FileEdit key={`${rev}\0${at}\0${mode}`} repo={repo} rev={rev} path={at} mode={mode} />;
}
