import { createFileRoute } from "@tanstack/react-router";
import { FileEdit } from "@/components/repo/file-edit";
import { repoHead } from "@/lib/code-meta";

/** A file edited in the browser (GitHub's `/edit/<branch>/<path>`), or `?new=1`: a new file in that folder. */
export const Route = createFileRoute("/$owner/$repo/edit/$rev/$")({
  validateSearch: (s: Record<string, unknown>): { new?: "1" } => (s.new === "1" || s.new === 1 ? { new: "1" } : {}),
  head: ({ match, params: { _splat: path } }) => repoHead(match, `Editing ${path || "a new file"}`),
  component: EditPage,
});

function EditPage() {
  const { repo } = Route.useRouteContext();
  const { rev, _splat: path = "" } = Route.useParams();
  const created = Route.useSearch().new === "1";
  return <FileEdit repo={repo} rev={rev} path={path.replace(/\/$/, "")} created={created} />;
}
