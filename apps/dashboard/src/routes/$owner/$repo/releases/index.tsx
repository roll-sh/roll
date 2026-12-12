import { createFileRoute, useRouter } from "@tanstack/react-router";
import { Tag } from "lucide-react";
import { ReleaseCard } from "@/components/code/releases";
import { Link } from "@/components/link";
import { branchesHref, newReleaseHref, releasesHref } from "@/components/repo/paths";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { primary } from "@/components/ui";
import { repoHead } from "@/lib/code-meta";
import { or404 } from "@/lib/public-pages";
import { RELEASES_PAGE } from "@/lib/repo-read";
import { canChange, useViewer } from "@/lib/viewer";

/** A repo's releases (GitHub's Releases), newest first, a page at a time; its writers draft new ones. */
export const Route = createFileRoute("/$owner/$repo/releases/")({
  validateSearch: (s: Record<string, unknown>): { before?: string } => (typeof s.before === "string" && s.before ? { before: s.before } : {}),
  loaderDeps: ({ search: { before } }) => ({ before }),
  loader: async ({ context: { repo }, deps: { before } }) => {
    const data = await import("@/lib/repo-data");
    const { releases, now } = await data.releases(repo, before);
    return { releases: or404(releases), now };
  },
  head: ({ match }) => repoHead(match, "Releases"),
  component: Releases,
  pendingComponent: () => <TableSkeleton rows={6} />,
});

function Releases() {
  const { repo } = Route.useRouteContext();
  const { releases, now } = Route.useLoaderData();
  const { before } = Route.useSearch();
  const router = useRouter();
  const writer = canChange(useViewer(), repo);
  const full = repo.full_name;
  const last = releases.at(-1);
  return (
    <div className="mx-auto max-w-4xl space-y-6">
      <div className="flex flex-wrap items-center gap-3">
        <h1 className="text-[20px] font-semibold tracking-[-0.04em]">Releases</h1>
        <Link href={branchesHref(full, "tags")} className="inline-flex items-center gap-1.5 text-[13px] text-muted hover:text-fg">
          <Tag className="size-3.5" strokeWidth={1.5} /> Tags
        </Link>
        {writer && (
          <Link href={newReleaseHref(full)} className={`${primary} ml-auto`}>
            Draft a new release
          </Link>
        )}
      </div>
      {releases.length === 0 ? (
        <div className="rounded-xl border border-line bg-panel px-6 py-12 text-center">
          <p className="text-[15px] font-medium">{before ? "No older releases." : "No releases yet."}</p>
          <p className="mt-1.5 text-[13px] text-muted">A release is a tag with notes and its source code to download.{writer ? "" : " Its writers publish them."}</p>
        </div>
      ) : (
        releases.map((r) => <ReleaseCard key={r.id} repo={full} release={r} now={now} writer={writer} linked onChanged={() => void router.invalidate()} />)
      )}
      {(before || (releases.length === RELEASES_PAGE && last)) && (
        <nav className="flex justify-center gap-3 text-[13px]" aria-label="Pages">
          {before && (
            <Link href={releasesHref(full)} className="text-muted hover:text-fg">
              Newest
            </Link>
          )}
          {releases.length === RELEASES_PAGE && last && (
            <Link href={`${releasesHref(full)}?before=${encodeURIComponent(last.id)}`} className="text-accent hover:underline">
              Older
            </Link>
          )}
        </nav>
      )}
    </div>
  );
}
