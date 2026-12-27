import { Bot, ChevronDown, Download, GitPullRequestCreate } from "lucide-react";
import { lazy, Suspense, useState } from "react";
import { useRouter } from "@tanstack/react-router";
import { Link } from "@/components/link";
import { formatCount } from "@/lib/format-count";
import { ROLL_API } from "@/lib/roll-api";
import type { Repo } from "@/lib/code-api";
import { remoteHost } from "@/lib/hosts";
import { canChange, useViewer } from "@/lib/viewer";
import { RetryImport } from "../code/retry-import";
import { VisibilityBadge } from "../code/shared";
import { CopyBlock, CopyLine } from "./clone-box";
import { DownloadLink } from "../code/download-link";
import { Dropdown } from "./dropdown";
import { LiveStrip } from "./live";
import { PAGE, Slash } from "./public-header";
import { RepoTabs } from "./repo-tabs";
import { StarButton } from "./star";
import { WatchButton } from "./watch";

const ConnectDialog = lazy(() => import("./connect-dialog"));

const button =
  "flex shrink-0 items-center gap-1.5 border border-line bg-panel px-2.5 text-[12.5px] text-muted transition-colors duration-150 hover:border-line-2 hover:text-fg";
const raised = `${button} h-7 rounded-md`;

/**
 * The repo in the header's crumbs, the page's one name for it: `owner / repo`, whether the world
 * can read it. Names only: the header's one mark is roll's (where it's mirrored to is in About).
 */
export function RepoCrumb({ repo }: { repo: Pick<Repo, "owner" | "name" | "full_name" | "visibility"> }) {
  return (
    <>
      <Link href={`/${repo.owner}`} className="flex min-h-6 min-w-6 shrink-[3] items-center text-muted transition-colors hover:text-fg">
        <span className="truncate">{repo.owner}</span>
      </Link>
      <Slash />
      <h1 className="min-w-0 truncate text-[14.5px] font-semibold tracking-[-0.02em]">
        <Link href={`/${repo.full_name}`} className="inline-flex min-h-6 items-center">{repo.name}</Link>
      </h1>
      <span className="ml-0.5 flex shrink-0 items-center">
        <VisibilityBadge visibility={repo.visibility} />
      </span>
    </>
  );
}

/**
 * The header's second row on a repo's pages: the section tabs, then the live numbers and what the
 * viewer can do with the repo (Connect an agent, New change, Clone). Writers' actions show once
 * the browser knows who's looking; the row keeps its height either way. What gives way as it
 * narrows goes by the row's own width, not the window's: a teammate panel beside the page
 * narrows it too.
 */
export function RepoBar({ repo }: { repo: Repo }) {
  const viewer = useViewer();
  const writer = canChange(viewer, repo);
  const [agent, setAgent] = useState(false);
  return (
    <>
      <RepoTabs repo={repo} writer={writer} />
      <div className="flex shrink-0 items-center gap-2 self-center">
        <span className="mr-2 @max-[68rem]/bar:hidden">
          <LiveStrip />
        </span>
        {writer && (
          <>
            <button type="button" onClick={() => setAgent(true)} className={raised} aria-label="Connect an agent">
              <Bot className="size-3.5" /> <span className="@max-[60rem]/bar:hidden">Connect an agent</span>
            </button>
            <NewChange repo={repo} />
          </>
        )}
        <WatchButton repo={repo} className={raised} />
        <StarButton repo={repo} />
        <Clone repo={repo} />
      </div>
      {agent && (
        <Suspense fallback={null}>
          <ConnectDialog open={agent} onClose={() => setAgent(false)} owner={repo.owner} info={viewer.status === "signed_in" ? viewer.info : null} manage={writer} />
        </Suspense>
      )}
    </>
  );
}

/** While a repo's history is still coming in: how far it's got, above the page. When its import
 * failed: why, and (for who can change the repo) Retry import, which goes on from what's stored. */
export function ImportNote({ repo }: { repo: Repo }) {
  const viewer = useViewer();
  const router = useRouter();
  if (repo.import?.state === "error") {
    return (
      <div className={`${PAGE} flex flex-wrap items-center gap-x-3 gap-y-1 pt-6 text-[12px]`}>
        <p className="min-w-0 text-danger">
          Importing history{repo.remote ? ` from ${remoteHost(repo.remote)}` : ""} failed{repo.import.error ? `: ${repo.import.error}` : "."}
        </p>
        {canChange(viewer, repo) && (
          <RetryImport
            repo={repo}
            onDone={() => void router.invalidate()}
            className="flex h-7 items-center gap-1.5 rounded-md border border-line-2 bg-raised px-2.5 text-[12px] font-medium text-fg inset-shadow-highlight transition-colors hover:border-line-3 disabled:opacity-60"
          />
        )}
      </div>
    );
  }
  if (repo.import?.state !== "importing") return null;
  return (
    <p className={`${PAGE} pt-6 text-[12px] text-subtle`}>
      <span className="shimmer">Importing history{repo.remote ? ` from ${remoteHost(repo.remote)}` : ""}</span>{" "}
      <span className="font-mono">
        {formatCount(repo.import.commits)}
        {repo.import.total ? ` / ${formatCount(repo.import.total)}` : ""}
      </span>
    </p>
  );
}

/** The default branch's files as one download: each part of a branch name encoded (it may hold `/`). */
const archiveUrl = (repo: Repo, ext: "zip" | "tar.gz") =>
  `${ROLL_API}/v1/code/repos/${repo.full_name}/archive/${repo.default_branch.split("/").map(encodeURIComponent).join("/")}.${ext}`;

/** Cloning (with roll, or plain git), downloading the files, and landing without a checkout, behind one button. */
function Clone({ repo }: { repo: Repo }) {
  return (
    <Dropdown
      className={`${raised} text-fg`}
      label={
        <>
          Clone <ChevronDown className="size-3.5 opacity-60" />
        </>
      }
    >
      <p className="text-[13px] font-semibold tracking-[-0.015em]">Clone</p>
      <CopyLine label="roll" text={`roll clone ${repo.full_name}`} className="mt-2" />
      <CopyLine label="git" text={`git clone ${repo.clone_url}`} className="mt-2" />
      <p className="mt-2 text-[12px] text-subtle">
        <span className="font-mono">roll push</span> on <span className="font-mono">{repo.default_branch}</span> lands, even from a stale base. On any other branch it
        opens a pull request. Plain <span className="font-mono">git push</span> does the same.
      </p>
      <p className="mt-3 flex flex-wrap items-center gap-x-3 gap-y-1 text-[12.5px]">
        {/* GitHub's Download ZIP: the default branch's files, without git (…/archive/{rev}.zip). */}
        <DownloadLink href={archiveUrl(repo, "zip")} open={repo.visibility === "public"} className="inline-flex items-center gap-1.5 text-accent hover:underline">
          <Download className="size-3.5" strokeWidth={1.5} /> Download ZIP
        </DownloadLink>
        <DownloadLink href={archiveUrl(repo, "tar.gz")} open={repo.visibility === "public"} className="text-muted hover:text-fg hover:underline">
          tar.gz
        </DownloadLink>
      </p>
      <p className="mt-4 text-[13px] font-semibold tracking-[-0.015em]">Land without a checkout</p>
      <div className="mt-2">
        <CopyBlock text={`roll land -R ${repo.full_name} -m "Fix typo" README.md`} />
      </div>
      <p className="mt-2 text-[12px] text-subtle">
        Prints the landed changeset, or exits <span className="font-mono">2</span> with the conflicting paths.
      </p>
    </Dropdown>
  );
}

/** How a change opens: push a branch (or ask the API); roll opens it and lands it. */
/** `inside`: in the dashboard's top row, which on a phone has no room for it (the pull requests say the same). */
export function NewChange({ repo, inside = false }: { repo: Repo; inside?: boolean }) {
  const branch = "my-change";
  return (
    <Dropdown
      className={inside ? `flex h-8 shrink-0 items-center gap-2 rounded-lg px-2 text-[13px] text-muted transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg @max-[56rem]/rp:w-8 @max-[56rem]/rp:justify-center @max-[56rem]/rp:px-0 @max-[47.5rem]/rp:size-10 @max-[30rem]/rp:hidden` : raised}
      label={
        <>
          <GitPullRequestCreate className="size-3.5" /> <span className={inside ? "@max-[56rem]/rp:sr-only" : "@max-[60rem]/bar:sr-only"}>New pull request</span>
        </>
      }
    >
      <p className="text-[13px] font-semibold tracking-[-0.015em]">Open a pull request</p>
      <p className="mt-1 text-[12px] text-muted">Push any branch but {repo.default_branch}: roll opens a pull request for it, runs its checks and lands it.</p>
      <div className="mt-3">
        <CopyBlock text={`git switch -c ${branch}\nroll commit -m "Describe it"\nroll push`} />
      </div>
      <p className="mt-3 text-[12px] text-subtle">
        Or hand it to an agent from{" "}
        <Link href={`/${repo.full_name}/work`} className="text-accent hover:underline">
          Issues
        </Link>
        .
      </p>
    </Dropdown>
  );
}
