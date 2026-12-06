import { createFileRoute } from "@tanstack/react-router";
import { Breadcrumbs } from "@/components/repo/breadcrumbs";
import { FileTree } from "@/components/repo/file-tree";
import { RefPicker } from "@/components/repo/ref-picker";
import { Directory } from "@/components/repo/sections";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { repoHead } from "@/lib/code-meta";
import { or404 } from "@/lib/public-pages";

/** A directory at any ref or changeset (`/tree/<rev>` is its root), the file tree beside it on wide screens. */
export const Route = createFileRoute("/$owner/$repo/tree/$rev/$")({
  loader: async ({ context: { repo }, params: { rev, _splat: path = "" } }) => {
    const data = await import("@/lib/repo-data");
    return or404(await data.directory(repo, rev, path));
  },
  head: ({ match, params: { repo, rev, _splat: path } }) => repoHead(match, `${path || repo} at ${rev}`),
  component: TreePage,
  pendingComponent: () => <TableSkeleton />,
});

function TreePage() {
  const { repo: r } = Route.useRouteContext();
  const { rev, _splat: path = "" } = Route.useParams();
  const data = Route.useLoaderData();
  return (
    <div className="flex gap-6">
      <FileTree repo={r.full_name} rev={rev} path={path} dir />
      <div className="min-w-0 flex-1 space-y-4">
        <div className="sticky top-16 z-10 -mx-1 flex flex-wrap items-center gap-3 bg-bg/90 px-1 py-2.5 backdrop-blur">
          <RefPicker repo={r.full_name} rev={rev} kind="tree" path={path} />
          <Breadcrumbs repo={r.full_name} rev={rev} path={path} />
        </div>
        <Directory repo={r} rev={rev} path={path} data={data} />
      </div>
    </div>
  );
}
