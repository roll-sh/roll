import { createFileRoute, useNavigate, useRouter } from "@tanstack/react-router";
import { ReleaseCard } from "@/components/code/releases";
import { Link } from "@/components/link";
import { releasesHref } from "@/components/repo/paths";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { excerpt, repoHead } from "@/lib/code-meta";
import { or404 } from "@/lib/public-pages";
import { canChange, useViewer } from "@/lib/viewer";

/** One release, by its tag (`/{owner}/{repo}/releases/tag/{tag}`, GitHub's address). */
export const Route = createFileRoute("/$owner/$repo/releases/tag/$")({
  loader: async ({ context: { repo }, params: { _splat } }) => {
    const data = await import("@/lib/repo-data");
    const { release, now } = await data.release(repo, _splat ?? "");
    return { release: or404(release), now };
  },
  head: ({ match, loaderData }) => {
    const r = loaderData?.release;
    return repoHead(match, r ? `Release ${r.name}` : "Release", { description: r?.body ? excerpt(r.body) : undefined });
  },
  component: ReleasePage,
  pendingComponent: () => <TableSkeleton rows={6} />,
});

function ReleasePage() {
  const { repo } = Route.useRouteContext();
  const { release, now } = Route.useLoaderData();
  const router = useRouter();
  const navigate = useNavigate();
  const writer = canChange(useViewer(), repo);
  const full = repo.full_name;
  return (
    <div className="mx-auto max-w-4xl space-y-4">
      <Link href={releasesHref(full)} className="text-[13px] text-muted hover:text-fg">
        ← All releases
      </Link>
      <ReleaseCard
        repo={full}
        release={release}
        now={now}
        writer={writer}
        linked={false}
        onChanged={(r) => (r ? void router.invalidate() : void navigate({ href: releasesHref(full) }))}
      />
    </div>
  );
}
