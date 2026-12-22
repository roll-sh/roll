import { ChevronDown, GitPullRequest, Lock, Plus, Search } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { usePollLoop } from "@/lib/use-poll-loop";
import { Link } from "@/components/link";
import { formatCount } from "@/lib/format-count";
import { codeApi, cloneCommand, languageShares, type CodeInfo, type Repo } from "@/lib/code-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { freeSpot, resourceKey } from "@/lib/workspace-resources";
import { useWorkspace, workspace } from "@/lib/workspace-store";
import { repoInScope, useOrgs } from "@/lib/org-scope";
import { shownOrgs, useShortcuts } from "@/lib/shortcuts";
import { CodeShell } from "./shell";
import { ago, Connecting, CopyButton, ErrorNote, Offline, useCopy } from "../ui";
import { useDismiss, walkArrows } from "../menu-keys";
import { useShownOwner } from "../agents/use-connection";
import { KindTile } from "../workspace/kind";
import { openNewProject } from "../workspace/new-project-open";
import { ProjectIcon } from "../workspace/project-icon";
import { RepoMark } from "./host-mark";
import { RetryImport } from "./retry-import";
import { remoteHost } from "@/lib/hosts";
import { POLL_MS } from "./shared";

/** Poll the control plane: code info and every repo. */
function useRepoList() {
  const [info, setInfo] = useState<CodeInfo | null>(null);
  const [repos, setRepos] = useState<Repo[] | null>(null);
  const [offline, setOffline] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const [i, r] = await Promise.all([codeApi.info(), codeApi.repos()]);
      setInfo(i);
      setRepos(r);
      setOffline(false);
    } catch {
      setOffline(true);
    }
  }, []);

  // Every POLL_MS while the tab is shown, at once when it's shown again.
  usePollLoop(refresh, POLL_MS);

  return { info, repos, offline, refresh };
}

const sheet = "rounded-xl border border-line-2 bg-sheet inset-shadow-highlight";
const small = "flex h-7 items-center gap-1.5 rounded-md border border-line-2 bg-raised px-2.5 text-[12px] font-medium inset-shadow-highlight transition-colors hover:border-line-3";
const solid = "flex h-7 items-center gap-1.5 rounded-md bg-fg px-2.5 text-[12px] font-medium text-bg transition-opacity hover:opacity-90";
const PROSE = new Set(["Markdown", "JSON", "YAML", "TOML", "Text", "XML", "reStructuredText"]);
/** Past this many, the page gets a filter. */
const FILTER_FROM = 9;

/**
 * `/dashboard/code`: every repository on this roll as a card, each with the project it's in. It's
 * where to find one, not where they're made: a repository is connected or started from its project
 * (the New project dialog, or the canvas's Add), so this page has no form of its own, only the way there.
 */
export function CodeRepos() {
  const ws = useWorkspace();
  const { info, repos: listed, offline, refresh } = useRepoList();
  const orgs = useOrgs();
  const kept = useShortcuts();
  const [error, setError] = useState<string | null>(null);
  const [q, setQ] = useState("");
  // An admin sees every owner's repositories; the owner they picked (the crumb's) shows first,
  // and "All owners" shows the rest.
  const shown = useShownOwner();
  // The switcher's context (lib/org-scope.ts): an org's repositories, or (personal) those under
  // none of the person's orgs, and of the orgs they show in their own view. An admin's personal context keeps every owner's.
  const ctx = orgs.scope !== "personal" || !shown?.admin;
  const every = listed && ctx ? listed.filter((r) => repoInScope(r, orgs.scope, orgs.orgs, shownOrgs(kept.list))) : listed;
  const [allOwners, setAllOwners] = useState(false);
  const scope = shown?.admin && shown.owner ? shown.owner : null;
  const outside = every && scope ? every.filter((r) => r.owner !== scope).length : 0;
  const scoped = every && scope && !allOwners ? every.filter((r) => r.owner === scope) : every;
  const home = new Map<string, WorkspaceProject>();
  for (const p of ws.projects) for (const r of p.resources) if (r.kind === "repo") home.set(r.ref, p);
  const needle = q.trim().toLowerCase();
  const repos = scoped && [...scoped].filter((r) => !needle || r.full_name.toLowerCase().includes(needle) || (r.description ?? "").toLowerCase().includes(needle)).sort((a, b) => b.updated_at - a.updated_at);
  const placed = scoped ? scoped.filter((r) => home.has(r.full_name)).length : 0;

  const add = (repo: Repo, p: WorkspaceProject) => {
    setError(null);
    const spot = freeSpot(p.resources);
    workspace.place(p.id, "repo", repo.full_name, spot.x, spot.y).catch((e) => setError(e instanceof Error ? e.message : String(e)));
  };

  return (
    <CodeShell crumb="Repositories">
      <div className="flex flex-wrap items-end justify-between gap-x-4 gap-y-3">
        <div className="min-w-0">
          <h1 className="text-2xl font-semibold tracking-[-0.04em]">Repositories</h1>
          <p className="mt-1 text-[13px] text-muted">
            {scoped && scoped.length > 0 ? (
              <>
                {scoped.length} {scoped.length === 1 ? "repository" : "repositories"} · {placed === scoped.length ? (placed === 1 ? "in a project" : "all in projects") : `${placed} in projects`}
                {info && info.stats.merges_today > 0 && <> · {formatCount(info.stats.merges_today)} landed today</>}
              </>
            ) : (
              "The code behind your projects."
            )}
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {scoped && scoped.length >= FILTER_FROM && (
            <label className="flex h-7 w-52 items-center gap-1.5 rounded-md border border-line-2 bg-canvas px-2 text-[12px] focus-within:border-accent/60">
              <Search className="size-3.5 shrink-0 text-subtle" />
              <input value={q} onChange={(e) => setQ(e.target.value)} placeholder="Filter repositories" aria-label="Filter repositories" spellCheck={false} className="min-w-0 flex-1 bg-transparent outline-none placeholder:text-subtle" />
            </label>
          )}
          {scope && outside > 0 && (
            <div className="flex rounded-lg border border-line-2 bg-canvas p-0.5" role="group" aria-label="Owners">
              {[
                [scope, false],
                [`All owners`, true],
              ].map(([label, all]) => (
                <button
                  key={String(all)}
                  type="button"
                  aria-pressed={allOwners === all}
                  onClick={() => setAllOwners(all as boolean)}
                  className={`h-6 rounded-md px-2 text-[11.5px] whitespace-nowrap transition-colors duration-150 ${allOwners === all ? "bg-raised text-fg inset-shadow-highlight" : "text-muted hover:text-fg"}`}
                >
                  {label}
                </button>
              ))}
            </div>
          )}
          {every && every.length > 0 && <AddRepository projects={ws.projects} className={solid} />}
        </div>
      </div>

      <ErrorNote error={error} />

      {offline && repos === null ? (
        <Offline />
      ) : repos === null || scoped === null || info === null ? (
        <Connecting />
      ) : scoped.length === 0 ? (
        <section className={`${sheet} arrive mt-6`}>
          <div className="mx-auto flex max-w-[440px] flex-col items-center px-6 py-14 text-center">
            <KindTile kind="repo" size={36} />
            <h2 className="mt-4 text-[15px] font-semibold tracking-[-0.03em]">{scope && outside > 0 ? `${scope} has no repositories yet` : "No repositories yet"}</h2>
            <p className="mt-1.5 text-[12.5px] leading-relaxed text-muted">
              A repository belongs to a project. Connect one from GitHub or start one on roll, and its pull requests, checks and agents show up on the project&apos;s canvas.
            </p>
            <div className="mt-5 flex flex-wrap justify-center gap-2">
              <AddRepository projects={ws.projects} className={solid} />
              {scope && outside > 0 && (
                <button onClick={() => setAllOwners(true)} className={small}>
                  Show all owners ({outside})
                </button>
              )}
            </div>
          </div>
        </section>
      ) : (
        <ul className="arrive mt-6 grid grid-cols-[repeat(auto-fill,minmax(min(100%,20rem),1fr))] gap-3">
          {repos.map((r) => (
            <RepoCard key={r.id} repo={r} project={home.get(r.full_name)} projects={ws.projects} onAdd={add} onRetried={() => void refresh()} />
          ))}
          {!needle && (
            <li>
              <AddRepository
                projects={ws.projects}
                bare
                className="flex h-full min-h-[148px] w-full flex-col items-center justify-center gap-1.5 rounded-xl border border-dashed border-line-2 p-4 text-center text-[12px] text-muted transition-colors duration-150 hover:border-line-3 hover:text-fg"
              >
                <span className="grid size-8 place-items-center rounded-lg border border-line-2 bg-raised text-fg inset-shadow-highlight">
                  <Plus className="size-4" />
                </span>
                <b className="mt-1 text-[12.5px] font-medium text-fg">Add a repository</b>
                <span className="max-w-[230px] text-subtle">From GitHub, GitLab or any git host, or a new one on roll, in the project it&apos;s for.</span>
              </AddRepository>
            </li>
          )}
          {needle && repos.length === 0 && <li className="col-span-full py-10 text-center text-[12.5px] text-subtle">No repository matches “{q.trim()}”.</li>}
        </ul>
      )}
    </CodeShell>
  );
}

/** One repository: what it is on top, how it's doing and whose it is along the bottom. The whole card opens it. */
function RepoCard({
  repo: r,
  project,
  projects,
  onAdd,
  onRetried,
}: {
  repo: Repo;
  project: WorkspaceProject | undefined;
  projects: WorkspaceProject[];
  onAdd: (r: Repo, p: WorkspaceProject) => void;
  onRetried: () => void;
}) {
  const { copied, copy } = useCopy();
  // What it's written in: the largest language that's code, not its prose or config.
  const shares = languageShares(r.languages);
  const language = (shares.find((l) => !PROSE.has(l.name)) ?? shares[0])?.name;
  const importing = r.import?.state === "importing";
  const failed = r.import?.state === "error";
  const fact = "flex shrink-0 items-center gap-1.5";
  return (
    <li className="group relative flex min-h-[148px] flex-col rounded-xl border border-line-2 bg-sheet p-3 shadow-card inset-shadow-highlight transition-[border-color,box-shadow] duration-150 hover:border-line-3 hover:shadow-card-hover">
      <div className="flex items-center gap-2.5">
        <RepoMark host={r.source} size={32} />
        <div className="min-w-0 flex-1 leading-tight">
          {/* The link covers the card; what else can be pressed sits above it. */}
          <Link href={`/${r.full_name}`} title={r.full_name} className="block truncate text-[13px] font-semibold tracking-[-0.015em] outline-none after:absolute after:inset-0 after:rounded-xl focus-visible:after:ring-2 focus-visible:after:ring-accent/60">
            {r.name}
          </Link>
          <div className="truncate text-[11px] text-subtle">{r.remote ? `${r.remote.path} on ${remoteHost(r.remote)}` : r.owner}</div>
        </div>
        <span className="relative z-10 hidden group-hover:block focus-within:block max-md:!hidden">
          <CopyButton id={r.id} text={cloneCommand(r)} copied={copied} onCopy={copy} />
        </span>
        <span className="flex h-5 shrink-0 items-center gap-1 rounded-full border border-line-2 px-1.5 text-[10.5px] text-muted">
          {r.visibility === "private" && <Lock className="size-2.5" />}
          {r.visibility === "private" ? "Private" : "Public"}
        </span>
      </div>
      <p className={`mt-3 line-clamp-2 text-[12px] leading-relaxed ${r.description ? "text-muted" : "text-subtle"}`}>{r.description ?? (r.head ? "No description." : "Empty. Push the first commit to fill it.")}</p>
      <div className="mt-auto flex min-h-6 items-center gap-3 pt-3 text-[11.5px] text-muted">
        {importing ? (
          <span className={fact}>
            <span className="shimmer">Importing</span>
            <span className="font-mono text-[10.5px] text-subtle">
              {formatCount(r.import!.commits)}
              {r.import!.total ? ` / ${formatCount(r.import!.total)}` : ""}
            </span>
          </span>
        ) : failed ? (
          <span className="relative z-10 flex min-w-0 items-center gap-2">
            <span className="shrink-0 text-danger" title={r.import!.error ?? undefined}>
              Import failed
            </span>
            <RetryImport repo={r} onDone={onRetried} className="flex h-6 shrink-0 items-center gap-1 rounded-md px-1.5 text-[11.5px] text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg disabled:opacity-60" />
          </span>
        ) : (
          <>
            {language && (
              <span className={fact}>
                <i aria-hidden className="size-1.5 rounded-full bg-fg/50" />
                {language}
              </span>
            )}
            {r.stats.open_changes > 0 && (
              <span className={fact} title={`${r.stats.open_changes} open ${r.stats.open_changes === 1 ? "change" : "changes"}`}>
                <GitPullRequest className="size-3.5 text-subtle" />
                {formatCount(r.stats.open_changes)}
              </span>
            )}
            {r.head && <span className="min-w-0 truncate text-subtle">Updated {ago(r.updated_at)}</span>}
          </>
        )}
        <span className="relative z-10 ml-auto flex min-w-0 shrink-0">
          {project ? (
            <Link
              href={`/dashboard/projects/${project.id}`}
              title={`On ${project.name}'s canvas`}
              className="flex h-6 min-w-0 items-center gap-1.5 rounded-md px-1.5 text-[11.5px] text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg"
            >
              <ProjectIcon project={project} className="size-4" />
              <span className="max-w-28 truncate">{project.name}</span>
            </Link>
          ) : (
            <ProjectMenu
              projects={projects}
              label="Add to a project"
              className="flex h-6 items-center gap-1 rounded-md border border-dashed border-line-3 px-1.5 text-[11.5px] text-muted transition-colors hover:text-fg"
              onPick={(p) => onAdd(r, p)}
            />
          )}
        </span>
      </div>
    </li>
  );
}

/** "Add repository": to the project it's for. One project, and it goes straight to its sheet; none, and a project comes first. */
function AddRepository({ projects, className, bare = false, children }: { projects: WorkspaceProject[]; className: string; /** What it shows is all `children`: no chevron. */ bare?: boolean; children?: React.ReactNode }) {
  const label = children ?? (
    <>
      <Plus className="size-3.5" /> Add repository
    </>
  );
  if (projects.length === 1)
    return (
      <Link href={`/dashboard/projects/${projects[0]!.id}?add=repo`} className={className}>
        {label}
      </Link>
    );
  return <ProjectMenu projects={projects} label={label} className={className} bare={bare} href={(p) => `/dashboard/projects/${p.id}?add=repo`} />;
}

/**
 * A button that asks which project: its menu lists them (each a link with `href`, or a press with
 * `onPick`), then a new one. With no project yet, the button opens New project itself.
 */
function ProjectMenu({
  projects,
  label,
  className,
  bare = false,
  href,
  onPick,
}: {
  projects: WorkspaceProject[];
  label: React.ReactNode;
  className: string;
  /** A trigger that fills its place (a card): no chevron, the menu over its middle. */
  bare?: boolean;
  href?: (p: WorkspaceProject) => string;
  onPick?: (p: WorkspaceProject) => void;
}) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLSpanElement>(null);
  useDismiss(open, () => setOpen(false), root);
  if (!projects.length)
    return (
      <button type="button" onClick={openNewProject} className={className}>
        {label}
      </button>
    );
  const item = "flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[12.5px] transition-colors hover:bg-fg/[0.05] focus-visible:bg-fg/[0.07]";
  return (
    <span ref={root} className={`relative ${bare ? "block h-full" : ""}`} onKeyDown={walkArrows}>
      <button type="button" onClick={() => setOpen((o) => !o)} aria-expanded={open} aria-haspopup="menu" className={className}>
        {label}
        {!bare && <ChevronDown className="size-3.5 opacity-60" />}
      </button>
      {open && (
        <span role="menu" className={`rise absolute z-30 block w-56 ${bare ? "top-[62%] left-1/2 -translate-x-1/2" : "top-full right-0 mt-1.5"} rounded-xl border border-line-2 bg-popover p-1 text-left font-normal text-fg shadow-pop inset-shadow-highlight`}>
          <span className="block px-2 pt-1 pb-1 text-[10.5px] font-medium text-subtle">Which project?</span>
          {projects.map((p) =>
            href ? (
              <Link key={p.id} href={href(p)} role="menuitem" className={item} onClick={() => setOpen(false)}>
                <ProjectIcon project={p} className="size-5" />
                <span className="truncate">{p.name}</span>
              </Link>
            ) : (
              <button
                key={p.id}
                type="button"
                role="menuitem"
                className={item}
                onClick={() => {
                  setOpen(false);
                  onPick?.(p);
                }}
              >
                <ProjectIcon project={p} className="size-5" />
                <span className="truncate">{p.name}</span>
              </button>
            ),
          )}
          <button
            type="button"
            role="menuitem"
            className={`${item} text-muted`}
            onClick={() => {
              setOpen(false);
              openNewProject();
            }}
          >
            <span className="grid size-5 place-items-center">
              <Plus className="size-3.5" />
            </span>
            New project
          </button>
        </span>
      )}
    </span>
  );
}
