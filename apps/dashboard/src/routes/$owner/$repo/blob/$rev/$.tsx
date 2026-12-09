import { createFileRoute, notFound } from "@tanstack/react-router";
import { FileView } from "@/components/repo/file-view";
import { FileSkeleton } from "@/components/repo/table-skeleton";
import { repoHead } from "@/lib/code-meta";
import { or404 } from "@/lib/public-pages";

/** One file, in the files workspace (the repo frame): highlighted with line selection and an outline, rendered for markdown, shown for images. */
export const Route = createFileRoute("/$owner/$repo/blob/$rev/$")({
  loaderDeps: ({ search }) => ({ plain: search.plain === "1" }),
  loader: async ({ context: { repo }, params: { rev, _splat: path = "" }, deps: { plain } }) => {
    // A file needs a path: `/blob/<rev>` alone is nothing.
    if (!path) throw notFound();
    const data = await import("@/lib/repo-data");
    return or404(await data.blob(repo, rev, path, plain));
  },
  head: ({ match, params: { rev, _splat: path } }) => repoHead(match, `${path} at ${rev}`),
  component: BlobPage,
  pendingComponent: FileSkeleton,
});

function BlobPage() {
  const { repo: r } = Route.useRouteContext();
  const { rev, _splat: path = "" } = Route.useParams();
  const data = Route.useLoaderData();
  return (
    <FileView repo={r.full_name} rev={rev} path={path} data={data} />
  );
}
