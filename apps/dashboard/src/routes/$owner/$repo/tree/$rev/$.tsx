import { createFileRoute, notFound, redirect } from "@tanstack/react-router";
import { Directory } from "@/components/repo/sections";
import { FolderSkeleton } from "@/components/repo/table-skeleton";
import { repoHead } from "@/lib/code-meta";

/** A directory at any ref or changeset (`/tree/<rev>` is its root), in the files workspace (the repo frame). */
export const Route = createFileRoute("/$owner/$repo/tree/$rev/$")({
  loader: async ({ context: { repo }, params: { rev, _splat: path = "" } }) => {
    const data = await import("@/lib/repo-data");
    const dir = await data.directory(repo, rev, path);
    if (dir) return dir;
    // A file (a hand-typed address, a link that guessed): its file page, if its folder lists it so.
    const cut = path.lastIndexOf("/");
    const parent = path ? await data.directory(repo, rev, cut < 0 ? "" : path.slice(0, cut)) : null;
    if (parent?.tree.entries.some((e) => e.path === path && e.kind === "file")) throw redirect({ href: (await import("@/components/repo/paths")).blobHref(repo.full_name, rev, path), statusCode: 308 });
    // A branch with a slash in an address that didn't encode it (pasted from GitHub).
    for (const s of (await import("@/lib/slash-rev")).slashSplits(rev, path))
      if (await data.directory(repo, s.rev, s.path)) throw redirect({ href: (await import("@/components/repo/paths")).treeHref(repo.full_name, s.rev, s.path), statusCode: 308 });
    throw notFound();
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
