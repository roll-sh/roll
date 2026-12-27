import { createFileRoute } from "@tanstack/react-router";
import { GitBranch, GitPullRequest, Search, Tag } from "lucide-react";
import { useState } from "react";
import { Link } from "@/components/link";
import { Portrait } from "@/components/repo/avatar";
import { listFind, listRow } from "@/components/repo/list-look";
import { branchesHref, changeHref, changesetHref, commitsHref, compareHref, newReleaseHref, releaseHref, treeHref } from "@/components/repo/paths";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { firstLine, shortId } from "@/lib/code-names";
import { repoHead } from "@/lib/code-meta";
import { or404 } from "@/lib/public-pages";
import { BRANCHES_READ } from "@/lib/repo-read";
import { ago } from "@/lib/time";
import { canChange, useViewer } from "@/lib/viewer";
import { ROLL_API } from "@/lib/roll-api";
import { newestVersionFirst } from "@/lib/versions";
import { DownloadLink } from "@/components/code/download-link";

type Tab = "branches" | "tags";
// As the ref picker reads them.
const isTag = (name: string) => name.startsWith("refs/tags/");
const short = (name: string) => name.replace(/^refs\/(tags|heads)\//, "");

/** A repo's branches and tags (GitHub's Branches and Tags pages): each with its latest changeset, the default first. */
export const Route = createFileRoute("/$owner/$repo/branches")({
  validateSearch: (s: Record<string, unknown>): { tab?: Tab } => (s.tab === "tags" ? { tab: "tags" } : {}),
  loader: async ({ context: { repo } }) => {
    const data = await import("@/lib/repo-data");
    const { refs, released, changes, now } = await data.branches(repo);
    return { refs: or404(refs), released, changes, now };
  },
  head: ({ match }) => repoHead(match, match.search.tab === "tags" ? "Tags" : "Branches"),
  component: Branches,
  pendingComponent: () => <TableSkeleton rows={8} />,
});

function Branches() {
  const { repo } = Route.useRouteContext();
  const { tab = "branches" } = Route.useSearch();
  const { refs, released, changes, now } = Route.useLoaderData();
  const writer = canChange(useViewer(), repo);
  const hasRelease = new Set(released);
  const [q, setQ] = useState("");
  const full = repo.full_name;
  const tags = refs.filter((r) => isTag(r.name));
  const branches = refs.filter((r) => !isTag(r.name)).sort((a, b) => Number(b.name === repo.default_branch) - Number(a.name === repo.default_branch) || (b.latest?.author.time ?? 0) - (a.latest?.author.time ?? 0));
  const branchNames = new Set(branches.map((r) => r.name));
  // Tags newest version first (v1.10 before v1.9, a release before its pre-releases; every tag has
  // a name, not every one a time read).
  const list = (tab === "tags" ? [...tags].sort((a, b) => newestVersionFirst(short(a.name), short(b.name))) : branches).filter((r) => !q.trim() || short(r.name).toLowerCase().includes(q.trim().toLowerCase()));
  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center gap-3">
        <nav className="flex gap-1" aria-label="Branches and tags">
          <Link href={branchesHref(full)} aria-current={tab === "branches" ? "page" : undefined} className={`inline-flex h-8 items-center gap-1.5 rounded-md px-2.5 text-[13px] ${tab === "branches" ? "bg-fg/[0.07] text-fg" : "text-muted hover:text-fg"}`}>
            <GitBranch className="size-3.5" /> Branches <span className="text-[12px] text-subtle tabular-nums">{branches.length}</span>
          </Link>
          <Link href={branchesHref(full, "tags")} aria-current={tab === "tags" ? "page" : undefined} className={`inline-flex h-8 items-center gap-1.5 rounded-md px-2.5 text-[13px] ${tab === "tags" ? "bg-fg/[0.07] text-fg" : "text-muted hover:text-fg"}`}>
            <Tag className="size-3.5" /> Tags <span className="text-[12px] text-subtle tabular-nums">{tags.length}</span>
          </Link>
        </nav>
        <label className="relative ml-auto flex items-center">
          <Search className="pointer-events-none absolute left-2.5 size-3.5 text-subtle" />
          <input type="search" value={q} onChange={(e) => setQ(e.target.value)} placeholder={`Find a ${tab === "tags" ? "tag" : "branch"}`} aria-label={`Find a ${tab === "tags" ? "tag" : "branch"}`} className={`${listFind} w-56 pl-8`} />
        </label>
      </div>
      {list.length === 0 ? (
        <p className="px-4 py-[10vh] text-center text-[13.5px] text-muted">{q.trim() ? `No ${tab === "tags" ? "tag" : "branch"} matches "${q.trim()}".` : tab === "tags" ? "No tags yet." : "No branches yet."}</p>
      ) : (
        <ul>
          {list.map((r) => (
            <li key={r.name} className={`group ${listRow} flex-wrap gap-y-1 text-[13px] max-sm:py-2`}>
              {isTag(r.name) ? <Tag className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} /> : <GitBranch className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} />}
              <span className="flex w-64 min-w-0 items-center gap-2 max-sm:w-auto">
              <Link href={treeHref(full, r.name)} title={short(r.name)} className="min-w-0 truncate text-[13.5px] font-medium hover:underline">
                {short(r.name)}
              </Link>
              {r.name === repo.default_branch && <span className="shrink-0 rounded bg-fg/[0.08] px-1.5 py-px text-[10.5px] text-muted">default</span>}
              {!isTag(r.name) && changes[r.name] && (
                // Its open pull request (a pushed branch opens one).
                <Link href={changeHref(full, changes[r.name].number)} title={changes[r.name].title} className="inline-flex shrink-0 items-center gap-1 rounded-md border border-line px-1.5 py-px text-[11.5px] text-muted hover:border-line-2 hover:text-fg">
                  <GitPullRequest className="size-3.5" strokeWidth={1.5} />#{changes[r.name].number}
                </Link>
              )}
              </span>
              {r.latest ? (
                <span className="flex min-w-0 flex-1 items-center gap-2 text-muted max-sm:basis-full">
                  <span title={r.latest.author.name} className="flex">
                    <Portrait name={r.latest.author.name} size={20} />
                  </span>
                  <Link href={changesetHref(full, r.latest.id)} className="min-w-0 truncate hover:text-fg">
                    {firstLine(r.latest.message) || "(no message)"}
                  </Link>
                </span>
              ) : (
                <span className="flex-1 font-mono text-[11.5px] text-subtle">{shortId(r.changeset)}</span>
              )}
              <span className="flex shrink-0 gap-3 opacity-0 transition-opacity group-focus-within:opacity-100 group-hover:opacity-100 max-sm:opacity-100 pointer-coarse:opacity-100">
              {isTag(r.name) &&
                (hasRelease.has(short(r.name)) ? (
                  <Link href={releaseHref(full, short(r.name))} className="shrink-0 text-[12.5px] text-muted hover:text-fg">
                    Release
                  </Link>
                ) : (
                  writer && (
                    <Link href={newReleaseHref(full, short(r.name))} className="shrink-0 text-[12.5px] text-muted hover:text-fg">
                      Make a release
                    </Link>
                  )
                ))}
              {r.name !== repo.default_branch && (
                // A branch: what it brings to the default one. A tag: what landed since it (named in
                // full where a branch has its name, which a short name would mean).
                <Link
                  href={isTag(r.name) ? compareHref(full, branchNames.has(short(r.name)) ? r.name : short(r.name), repo.default_branch) : compareHref(full, repo.default_branch, short(r.name))}
                  rel="nofollow"
                  className="shrink-0 text-[12.5px] text-muted hover:text-fg"
                >
                  {isTag(r.name) ? "Since" : "Compare"}
                </Link>
              )}
              <Link href={commitsHref(full, r.name)} className="shrink-0 text-[12.5px] text-muted hover:text-fg">
                Commits
              </Link>
              {/* Its files without git (GitHub's per-branch and per-tag Download ZIP). */}
              <DownloadLink
                // A tag by its own name (the file's too, as a release's), unless a branch has it.
                href={`${ROLL_API}/v1/code/repos/${full}/archive/${(isTag(r.name) && !branchNames.has(short(r.name)) ? short(r.name) : r.name).split("/").map(encodeURIComponent).join("/")}.zip`}
                open={repo.visibility === "public"}
                className="shrink-0 text-[12.5px] text-muted hover:text-fg"
                title={`${short(r.name)}'s files as a ZIP`}
              >
                ZIP
              </DownloadLink>
              </span>
              {r.latest && <span className="w-14 shrink-0 text-right text-[12.5px] text-subtle max-sm:hidden">{ago(r.latest.author.time, now)}</span>}
            </li>
          ))}
        </ul>
      )}
      {refs.length > BRANCHES_READ && <p className="text-[11.5px] text-subtle">The latest changeset is shown for the first {BRANCHES_READ} refs; the others open from their name.</p>}
    </div>
  );
}
