import { createFileRoute } from "@tanstack/react-router";
import { Directory } from "@/components/repo/sections";
import { FolderSkeleton } from "@/components/repo/table-skeleton";
import { repoHead } from "@/lib/code-meta";
import { or404 } from "@/lib/public-pages";

/** A directory at any ref or changeset (`/tree/<rev>` is its root), in the files workspace (the repo frame). */
export const Route = createFileRoute("/$owner/$repo/tree/$rev/$")({
  loader: async ({ context: { repo }, params: { rev, _splat: path = "" } }) => {
    const data = await import("@/lib/repo-data");
    return or404(await data.directory(repo, rev, path));
  },
  head: ({ match, params: { repo, rev, _splat: path } }) => repoHead(match, `${path || repo} at ${rev}`),
  component: TreePage,
  pendingComponent: FolderSkeleton,
});

function TreePage() {
  const { repo: r } = Route.useRouteContext();
  const { rev, _splat: path = "" } = Route.useParams();
  const data = Route.useLoaderData();
  return <Directory repo={r} rev={rev} path={path} data={data} flat />;
}
