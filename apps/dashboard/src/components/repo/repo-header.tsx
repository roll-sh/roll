import { Bot, ChevronDown, GitPullRequestCreate } from "lucide-react";
import { lazy, Suspense, useState } from "react";
import { Link } from "@/components/link";
import { formatCount } from "@/lib/redis-api";
import { codeApi, type Repo } from "@/lib/code-api";
import { remoteHost } from "@/lib/hosts";
import { canChange, useViewer } from "@/lib/viewer";
import { HostIcon } from "../code/host-mark";
import { VisibilityBadge } from "../code/shared";
import { Monogram } from "./avatar";
import { CopyBlock, CopyLine } from "./clone-box";
import { Dropdown } from "./dropdown";
import { LiveStrip } from "./live";
import { PAGE, Slash } from "./public-header";
import { RepoTabs } from "./repo-tabs";

const ConnectDialog = lazy(() => import("./connect-dialog"));

const raised = "flex h-8 shrink-0 items-center gap-1.5 rounded-lg border border-line bg-panel px-3 text-[13px] text-muted transition-colors duration-150 hover:border-line-2 hover:text-fg";
const solid = "flex h-8 shrink-0 items-center gap-1.5 rounded-lg bg-fg px-3 text-[13px] font-medium text-bg transition-opacity duration-150 hover:opacity-85";

/** `owner / repo` in the header's crumbs. */
export function RepoCrumb({ repo }: { repo: Pick<Repo, "owner" | "name" | "full_name"> }) {
  return (
    <>
      <Link href={`/${repo.owner}`} className="flex min-w-0 items-center gap-2 text-muted transition-colors hover:text-fg">
        <Monogram name={repo.owner} size={22} />
        <span className="truncate max-sm:max-w-[7rem]">{repo.owner}</span>
      </Link>
      <Slash />
      <Link href={`/${repo.full_name}`} className="min-w-0 truncate font-semibold tracking-[-0.02em] text-fg">
        {repo.name}
      </Link>
    </>
  );
}

/**
 * The repo's name and what the viewer can do with it (Connect an agent, New change, Clone), the
 * live strip, and the section tabs. Writers' actions show once the browser knows who's looking;
 * the row keeps its height either way.
 */
export function RepoHeader({ repo }: { repo: Repo }) {
  const viewer = useViewer();
  const writer = canChange(viewer, repo);
  const [agent, setAgent] = useState(false);
  return (
    <div className="border-b border-line">
      <div className={`${PAGE} pt-7`}>
        <div className="flex flex-wrap items-center justify-between gap-x-6 gap-y-4">
          <div className="flex min-w-0 items-center gap-2.5">
            <h1 className="min-w-0 truncate text-[24px] leading-tight font-semibold tracking-[-0.045em]">{repo.name}</h1>
            <VisibilityBadge visibility={repo.visibility} />
            {repo.remote && (
              <a
                href={repo.remote.web_url}
                target="_blank"
                rel="noreferrer"
                className="inline-flex min-w-0 items-center gap-1.5 rounded-full border border-line px-2 py-0.5 text-[11.5px] text-muted transition hover:border-line-2 hover:text-fg"
                title={`Mirrored to ${remoteHost(repo.remote)}`}
              >
                <HostIcon kind={repo.remote.kind} className="size-3.5 shrink-0" /> <span className="truncate">{repo.remote.path}</span>
              </a>
            )}
          </div>
          <div className="flex flex-wrap items-center gap-2">
            {writer && (
              <>
                <button type="button" onClick={() => setAgent(true)} className={raised}>
                  <Bot className="size-3.5" /> Connect an agent
                </button>
                <NewChange repo={repo} />
              </>
            )}
            <Clone repo={repo} />
          </div>
        </div>
        <div className="mt-3 min-h-5">
          <LiveStrip />
        </div>
        {repo.import?.state === "importing" && (
          <p className="mt-3 text-[12px] text-subtle">
            <span className="shimmer">Importing history{repo.remote ? ` from ${remoteHost(repo.remote)}` : ""}</span>{" "}
            <span className="font-mono">
              {formatCount(repo.import.commits)}
              {repo.import.total ? ` / ${formatCount(repo.import.total)}` : ""}
            </span>
          </p>
        )}
        <div className="mt-5">
          <RepoTabs repo={repo} writer={writer} />
        </div>
      </div>
      {agent && (
        <Suspense fallback={null}>
          <ConnectDialog open={agent} onClose={() => setAgent(false)} owner={repo.owner} info={viewer.status === "signed_in" ? viewer.info : null} manage={writer} />
        </Suspense>
      )}
    </div>
  );
}

/** Clone over https, and landing without a checkout, behind one button. */
function Clone({ repo }: { repo: Repo }) {
  const land = `curl -X POST \\
  ${codeApi.url(repo.full_name)}/land \\
  -H 'content-type: application/json' \\
  -d '{"base":"${repo.default_branch}","message":"Fix typo",
       "files":{"README.md":{"content":"…"}}}'`;
  return (
    <Dropdown
      className={solid}
      label={
        <>
          Clone <ChevronDown className="size-3.5 opacity-60" />
        </>
      }
    >
      <p className="text-[13px] font-semibold tracking-[-0.015em]">Clone</p>
      <CopyLine label="https" text={`git clone ${repo.clone_url}`} className="mt-2" />
      <p className="mt-2 text-[12px] text-subtle">
        A push to <span className="font-mono">{repo.default_branch}</span> lands. A push to any other branch opens a change.
      </p>
      <p className="mt-4 text-[13px] font-semibold tracking-[-0.015em]">Land without a checkout</p>
      <div className="mt-2">
        <CopyBlock text={land} />
      </div>
      <p className="mt-2 text-[12px] text-subtle">
        Answers with the landed changeset, or <span className="font-mono">409</span> and the conflicting paths.
      </p>
    </Dropdown>
  );
}

/** How a change opens: push a branch (or ask the API); roll opens it and lands it. */
function NewChange({ repo }: { repo: Repo }) {
  const branch = "my-change";
  return (
    <Dropdown
      className={raised}
      label={
        <>
          <GitPullRequestCreate className="size-3.5" /> New change
        </>
      }
    >
      <p className="text-[13px] font-semibold tracking-[-0.015em]">Open a change</p>
      <p className="mt-1 text-[12px] text-muted">Push any branch but {repo.default_branch}: roll opens a change for it, runs its checks and lands it.</p>
      <div className="mt-3">
        <CopyBlock text={`git switch -c ${branch}\ngit commit -am "Describe it"\ngit push origin ${branch}`} />
      </div>
      <p className="mt-3 text-[12px] text-subtle">
        Or <span className="font-mono">POST …/changes</span>, or hand it to an agent from{" "}
        <Link href={`/${repo.full_name}/work`} className="text-accent hover:underline">
          Work
        </Link>
        .
      </p>
    </Dropdown>
  );
}
