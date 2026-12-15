import { createFileRoute, notFound, redirect } from "@tanstack/react-router";
import { FileView } from "@/components/repo/file-view";
import { FileSkeleton } from "@/components/repo/table-skeleton";
import { repoHead } from "@/lib/code-meta";

/** One file, in the files workspace (the repo frame): highlighted with line selection and an outline, rendered for markdown, shown for images. */
export const Route = createFileRoute("/$owner/$repo/blob/$rev/$")({
  // Blame is in the code view: `?blame=1` (a shared link, "Blame before") opens a markdown file there.
  loaderDeps: ({ search }) => ({ plain: search.plain === "1" || search.blame === "1" }),
  loader: async ({ context: { repo }, params: { rev, _splat: path = "" }, deps: { plain }, location }) => {
    // A file needs a path: `/blob/<rev>` alone is nothing.
    if (!path) throw notFound();
    const data = await import("@/lib/repo-data");
    const file = await data.blob(repo, rev, path, plain);
    if (file) return file;
    // A folder (a README's link to `examples/`, a hand-typed address): its folder page.
    if (await data.directory(repo, rev, path)) throw redirect({ href: (await import("@/components/repo/paths")).treeHref(repo.full_name, rev, path), statusCode: 308 });
    // A branch with a slash in an address that didn't encode it (pasted from GitHub): its query kept.
    const to = await (await import("@/lib/slash-rev")).slashTarget(repo, rev, path);
    if (to) {
      const paths = await import("@/components/repo/paths");
      throw redirect({ href: to.path ? `${paths.blobHref(repo.full_name, to.rev, to.path)}${location.searchStr}` : paths.treeHref(repo.full_name, to.rev, ""), statusCode: 302 });
    }
    throw notFound();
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
    <FileView repo={r.full_name} rev={rev} path={path} open={r.visibility === "public"} defaultBranch={r.default_branch} data={data} />
  );
}
