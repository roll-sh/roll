import type { ReactNode } from "react";
import { GitBranch, Link2, Tag } from "lucide-react";
import { GitHubMark } from "@/components/code/github-mark";
import { Link } from "@/components/link";
import { Topic } from "@/components/owner/topic";
import type { Release, Repo } from "@/lib/code-api";
import { formatCount } from "@/lib/format-count";
import type { DirectoryData } from "@/lib/repo-read";
import { ago, formatDate } from "@/lib/time";
import { canChange, useViewer } from "@/lib/viewer";
import { Portrait } from "./avatar";
import { EditLink } from "./edit-links";
import { Languages } from "./meta";
import { newReleaseHref, releaseHref, releasesHref } from "./paths";
import { RefPicker } from "./ref-picker";
import { Directory } from "./sections";

export const RAIL_H2 = "text-[13px] font-semibold tracking-[-0.01em]";

/** A repo's files and README on its default branch, under the branch they're on: its public page, and its page in a project. */
export function HomeFiles({ repo: r, dir }: { repo: Repo; dir: DirectoryData }) {
  return (
    <div className="min-w-0 space-y-4">
      <div className="flex flex-wrap items-center gap-3">
        <RefPicker repo={r.full_name} rev={r.default_branch} kind="tree" defaultBranch={r.default_branch} />
        <Link href={`/${r.full_name}/commits/${encodeURIComponent(r.default_branch)}`} className="flex min-h-6 items-center gap-1.5 text-[13px] text-muted hover:text-fg">
          <GitBranch className="size-4" />
          <span className="font-mono tabular-nums">{formatCount(r.stats.changesets)}</span> changesets
        </Link>
        <span className="ml-auto flex items-center gap-3">
          <EditLink repo={r.full_name} rev={r.default_branch} path="" mode="new" className="flex min-h-6 items-center gap-1.5 text-[13px] text-muted hover:text-fg" />
        </span>
      </div>
      <Directory repo={r} rev={r.default_branch} path="" data={dir} />
    </div>
  );
}

/** Whose it is, what it's for and where else it lives. */
export function About({ repo, children }: { repo: Repo; children?: ReactNode }) {
  return (
    <section>
      <h2 className={RAIL_H2}>About</h2>
      {/* Whose it is: the header names them, their picture is here. */}
      <Link href={`/${repo.owner}`} className="mt-3 flex w-fit max-w-full items-center gap-2.5 text-[14px] font-medium transition-colors duration-150 hover:text-accent">
        <Portrait name={repo.owner} size={28} org={repo.owner_kind === "org"} />
        <span className="truncate">{repo.owner}</span>
      </Link>
      <p className="mt-3 text-[14px] leading-relaxed text-muted">{repo.description ?? <span className="text-subtle">No description.</span>}</p>
      {(repo.topics?.length ?? 0) > 0 && (
        <div className="mt-3 flex flex-wrap gap-1.5">
          {repo.topics?.map((t) => (
            <Topic key={t} owner={repo.owner} topic={t} />
          ))}
        </div>
      )}
      <div className="mt-3 flex items-center gap-1.5 font-mono text-[11.5px] text-subtle">
        {repo.remote?.kind === "github" ? <GitHubMark className="size-3.5 shrink-0" /> : <Link2 className="size-3.5 shrink-0" />}
        {repo.remote ? (
          <a href={repo.remote.web_url} target="_blank" rel="noreferrer" className="truncate text-accent hover:underline">
            {repo.remote.web_url.replace(/^https?:\/\//, "")}
          </a>
        ) : (
          <span>native on roll · since {formatDate(repo.created_at)}</span>
        )}
      </div>
      {children}
    </section>
  );
}

export function LatestRelease({ repo, release, now }: { repo: Repo; release: Release | null; now: number }) {
  const viewer = useViewer();
  return (
    <section>
      <h2 className={RAIL_H2}>
        <Link href={releasesHref(repo.full_name)} className="hover:text-accent">
          Releases
        </Link>
      </h2>
      {release ? (
        <Link href={releaseHref(repo.full_name, release.tag)} className="group mt-2 flex items-start gap-2">
          <Tag className="mt-0.5 size-4 shrink-0 text-muted" strokeWidth={1.5} />
          <span className="min-w-0">
            <span className="flex items-center gap-2">
              <span className="truncate font-medium group-hover:underline">{release.name}</span>
              <span className="shrink-0 rounded-full border border-line-2 px-2 py-px text-[11px]">Latest</span>
            </span>
            <span className="text-[12px] text-subtle">{ago(release.published_at ?? release.created_at, now)}</span>
          </span>
        </Link>
      ) : (
        <p className="mt-2 text-subtle">
          No releases published.{" "}
          {canChange(viewer, repo) && (
            <Link href={newReleaseHref(repo.full_name)} className="text-accent hover:underline">
              Create one
            </Link>
          )}
        </p>
      )}
    </section>
  );
}

export function RepoLanguages({ repo }: { repo: Repo }) {
  if (!Object.keys(repo.languages).length) return null;
  return (
    <section>
      <h2 className={`${RAIL_H2} mb-3`}>Languages</h2>
      <Languages languages={repo.languages} />
    </section>
  );
}
