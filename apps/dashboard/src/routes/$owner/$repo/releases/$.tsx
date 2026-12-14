import { createFileRoute, useNavigate, useRouter } from "@tanstack/react-router";
import { Tag } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { ReleaseCard, ReleaseForm } from "@/components/code/releases";
import { WatchReleases } from "@/components/code/watch-releases";
import { Link } from "@/components/link";
import { branchesHref, newReleaseHref, releaseHref, releasesHref } from "@/components/repo/paths";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { Connecting, primary } from "@/components/ui";
import { codeApi, type Release } from "@/lib/code-api";
import { releasesApi } from "@/lib/releases-api";
import { excerpt, repoHead } from "@/lib/code-meta";
import { sinceTag } from "@/lib/release-since";
import { RELEASES_PAGE } from "@/lib/repo-read";
import { canChange, useViewer } from "@/lib/viewer";

/**
 * A repo's releases (GitHub's addresses): `/releases` a page at a time, newest first;
 * `/releases/tag/{tag}` one; `/releases/new` (`?tag=` fills it in) its writers' form. One route,
 * whose loader loads with the pages (`lib/releases-load.ts`): the entry every page loads keeps a stub.
 */
export const Route = createFileRoute("/$owner/$repo/releases/$")({
  validateSearch: (s: Record<string, unknown>): { before?: string; tag?: string } => ({
    ...(typeof s.before === "string" && s.before ? { before: s.before } : {}),
    ...(typeof s.tag === "string" && s.tag ? { tag: s.tag } : {}),
  }),
  loaderDeps: ({ search: { before } }) => ({ before }),
  loader: async ({ context: { repo }, params: { _splat }, deps: { before } }) => (await import("@/lib/releases-load")).loadReleases(repo, (_splat ?? "").replace(/\/$/, ""), before),
  head: ({ match, loaderData: p }) =>
    p?.kind === "one"
      ? repoHead(match, `Release ${p.release.name}`, { description: p.release.body ? excerpt(p.release.body) : undefined })
      : p?.kind === "new"
        ? { meta: [{ title: "New release · roll" }, { name: "robots", content: "noindex" }] }
        : repoHead(match, "Releases"),
  component: function ReleasesPage() {
    const p = Route.useLoaderData();
    return p.kind === "list" ? <List releases={p.releases} now={p.now} /> : p.kind === "one" ? <One release={p.release} now={p.now} /> : <New />;
  },
  pendingComponent: () => <TableSkeleton rows={6} />,
});

function List({ releases, now }: { releases: Release[]; now: number }) {
  const { repo } = Route.useRouteContext();
  const { before } = Route.useSearch();
  const router = useRouter();
  const writer = canChange(useViewer(), repo);
  const full = repo.full_name;
  const last = releases.at(-1);
  // A public repo's page is served as read by no one, without its drafts: for a writer, the list
  // is read again as them once the browser knows them (`repo-data`'s releases read as the viewer).
  const reread = useRef(false);
  useEffect(() => {
    if (!writer || reread.current) return;
    reread.current = true;
    void router.invalidate();
  }, [writer, router]);
  return (
    <div className="mx-auto max-w-4xl space-y-6">
      <div className="flex flex-wrap items-center gap-3">
        <h1 className="text-[20px] font-semibold tracking-[-0.04em]">Releases</h1>
        <Link href={branchesHref(full, "tags")} className="inline-flex items-center gap-1.5 text-[13px] text-muted hover:text-fg">
          <Tag className="size-3.5" strokeWidth={1.5} /> Tags
        </Link>
        <span className="ml-auto flex flex-wrap items-center gap-2">
          <WatchReleases repo={full} />
          {writer && (
            <Link href={newReleaseHref(full)} className={primary}>
              Draft a new release
            </Link>
          )}
        </span>
      </div>
      {releases.length === 0 ? (
        <div className="rounded-xl border border-line bg-panel px-6 py-12 text-center">
          <p className="text-[15px] font-medium">{before ? "No older releases." : "No releases yet."}</p>
          <p className="mt-1.5 text-[13px] text-muted">A release is a tag with notes and its source code to download.{writer ? "" : " Its writers publish them."}</p>
        </div>
      ) : (
        releases.map((r, i) => (
          <ReleaseCard
            key={r.id}
            repo={full}
            open={repo.visibility === "public"}
            release={r}
            now={now}
            writer={writer}
            linked
            since={sinceTag(releases, i)}
            onChanged={() => void router.invalidate()}
          />
        ))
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

function One({ release, now }: { release: Release; now: number }) {
  const { repo } = Route.useRouteContext();
  const router = useRouter();
  const navigate = useNavigate();
  const writer = canChange(useViewer(), repo);
  const full = repo.full_name;
  // The release before it, for "Changes since" (by version where the tags are versions): asked for
  // after the page shows, among the newest releases.
  const [since, setSince] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    releasesApi.list(full, { limit: 100 }).then(
      (rs) => {
        if (!live) return;
        const at = rs.findIndex((o) => o.id === release.id);
        setSince(at >= 0 ? sinceTag(rs, at) : sinceTag([release, ...rs], 0));
      },
      () => {},
    );
    return () => {
      live = false;
    };
  }, [full, release.id]);
  return (
    <div className="mx-auto max-w-4xl space-y-4">
      <Link href={releasesHref(full)} className="text-[13px] text-muted hover:text-fg">
        ← All releases
      </Link>
      <ReleaseCard
        repo={full}
        open={repo.visibility === "public"}
        release={release}
        now={now}
        writer={writer}
        linked={false}
        since={since}
        onChanged={(r) => (r ? void router.invalidate() : void navigate({ href: releasesHref(full) }))}
      />
    </div>
  );
}

function New() {
  const { repo } = Route.useRouteContext();
  const { tag } = Route.useSearch();
  const viewer = useViewer();
  const navigate = useNavigate();
  const full = repo.full_name;
  const writer = canChange(viewer, repo);
  // Where a new tag can be made: the branches, the default first. And the tags there are already
  // (a release of one keeps it where it is).
  const [branches, setBranches] = useState<string[]>([repo.default_branch]);
  const [tags, setTags] = useState<string[]>([]);
  useEffect(() => {
    if (!writer) return;
    let live = true;
    codeApi
      .refs(full)
      .then((refs) => {
        const names = refs.map((r) => r.name).filter((n) => !n.startsWith("refs/"));
        if (!live) return;
        setBranches([repo.default_branch, ...names.filter((n) => n !== repo.default_branch)]);
        const all = refs.map((r) => r.name).flatMap((n) => (n.startsWith("refs/tags/") ? [n.slice("refs/tags/".length)] : []));
        setTags(all);
        // A tag with a release already isn't one to pick (a second release of it is refused): the
        // newest hundred releases' tags are left out.
        releasesApi.list(full, { limit: 100 }).then(
          (rs) => live && setTags(all.filter((t) => !rs.some((r) => r.tag === t))),
          () => {},
        );
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [writer, full, repo.default_branch]);
  if (viewer.status === "checking" || (viewer.status === "signed_in" && !viewer.info)) return <Connecting shape="lines" rows={6} label="Checking your access…" />;
  if (!writer) {
    return (
      <div className="mx-auto max-w-md py-16 text-center">
        <h2 className="text-[18px] font-semibold tracking-[-0.03em]">Releases are published by the people who write to {repo.name}</h2>
        <p className="mt-2 text-[13.5px] text-muted">{viewer.status === "signed_in" ? "Your account can read this repository but not change it." : "Sign in with an account that can change this repository."}</p>
        {viewer.status !== "signed_in" && (
          <Link href={`/signin?return_to=${encodeURIComponent(`/${full}/releases/new`)}`} className="mt-6 inline-flex h-8 items-center rounded-lg bg-fg px-3 text-[13px] font-medium text-bg transition hover:opacity-85">
            Sign in
          </Link>
        )}
      </div>
    );
  }
  return (
    <div className="mx-auto max-w-3xl space-y-4">
      <h1 className="text-[20px] font-semibold tracking-[-0.04em]">New release</h1>
      <ReleaseForm
        repo={full}
        initialTag={tag}
        branches={branches}
        tags={tags}
        defaultBranch={repo.default_branch}
        onCancel={() => void navigate({ href: releasesHref(full) })}
        onSaved={(r) => void navigate({ href: releaseHref(full, r.tag) })}
      />
    </div>
  );
}
