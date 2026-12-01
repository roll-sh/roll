import { ChevronDown, Lock, Plus } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { Link } from "@/components/link";
import { formatCount } from "@/lib/redis-api";
import { codeApi, cloneCommand, formatMergeRate, shortId, type CodeInfo, type Repo } from "@/lib/code-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { freeSpot, resourceKey } from "@/lib/workspace-resources";
import { useWorkspace, workspace } from "@/lib/workspace-store";
import { CodeShell } from "./shell";
import { Connecting, CopyButton, ErrorNote, Offline, useCopy, useDismiss, walkArrows } from "../ui";
import { useShownOwner } from "../agents/use-connection";
import { KindTile } from "../workspace/kind";
import { openNewProject } from "../workspace/new-project";
import { ProjectIcon } from "../workspace/project-icon";
import { RepoMark } from "../workspace/repo-picker";
import { POLL_MS, Segmented } from "./shared";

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

  useEffect(() => {
    let alive = true;
    let timer: ReturnType<typeof setTimeout>;
    const loop = async () => {
      await refresh();
      if (alive) timer = setTimeout(loop, POLL_MS);
    };
    loop();
    return () => {
      alive = false;
      clearTimeout(timer);
    };
  }, [refresh]);

  return { info, repos, offline };
}

const sheet = "rounded-xl border border-line-2 bg-sheet inset-shadow-highlight";
const small = "flex h-7 items-center gap-1.5 rounded-md border border-line-2 bg-raised px-2.5 text-[12px] font-medium inset-shadow-highlight transition-colors hover:border-line-3";
const solid = "flex h-7 items-center gap-1.5 rounded-md bg-fg px-2.5 text-[12px] font-medium text-bg transition-opacity hover:opacity-90";

/**
 * `/dashboard/code`: every repository on this roll, each with the project it's in. It's a list to
 * find one in, not where they're made: a repository is connected or started from its project (the
 * New project dialog, or the canvas's Add), so this page has no form of its own, only the way there.
 */
export function CodeRepos() {
  const ws = useWorkspace();
  const { info, repos: every, offline } = useRepoList();
  const [error, setError] = useState<string | null>(null);
  // An admin sees every owner's repositories; the owner they picked (the crumb's) shows first,
  // and "All owners" shows the rest.
  const shown = useShownOwner();
  const [allOwners, setAllOwners] = useState(false);
  const scope = shown?.admin && shown.owner ? shown.owner : null;
  const repos = every && scope && !allOwners ? every.filter((r) => r.owner === scope) : every;
  const others = every && repos ? every.length - repos.length : 0;
  const home = new Map<string, WorkspaceProject>();
  for (const p of ws.projects) for (const r of p.resources) if (r.kind === "repo") home.set(r.ref, p);

  const add = (repo: Repo, p: WorkspaceProject) => {
    setError(null);
    const spot = freeSpot(p.resources);
    workspace.place(p.id, "repo", repo.full_name, spot.x, spot.y).catch((e) => setError(e instanceof Error ? e.message : String(e)));
  };

  return (
    <CodeShell crumb="Repositories" actions={<AddRepository projects={ws.projects} className={small} />}>
      <h1 className="text-2xl font-semibold tracking-[-0.04em]">Repositories</h1>
      <p className="mt-1 text-[13px] text-muted">Every repository on this roll, and the project each one is in.</p>

      <ErrorNote error={error} />

      {scope && every && every.length > 0 && (
        <div className="mt-5 flex items-center gap-3 whitespace-nowrap">
          <Segmented
            value={allOwners ? "all" : "shown"}
            options={[
              { label: scope, value: "shown" },
              { label: `All owners (${every.length})`, value: "all" },
            ]}
            onChange={(v) => setAllOwners(v === "all")}
          />
          <span className="text-[12px] text-subtle">Signed in as admin</span>
        </div>
      )}

      {offline && repos === null ? (
        <Offline />
      ) : repos === null || info === null ? (
        <Connecting />
      ) : repos.length === 0 ? (
        <section className={`${sheet} arrive mt-6`}>
          <div className="mx-auto flex max-w-[440px] flex-col items-center px-6 py-14 text-center">
            <KindTile kind="repo" size={36} />
            <h2 className="mt-4 text-[15px] font-semibold tracking-[-0.03em]">{scope && others > 0 ? `${scope} has no repositories yet` : "No repositories yet"}</h2>
            <p className="mt-1.5 text-[12.5px] leading-relaxed text-muted">
              A repository belongs to a project. Connect one from GitHub or start one on roll, and its changes, checks and agents show up on the project&apos;s canvas.
            </p>
            <div className="mt-5 flex flex-wrap justify-center gap-2">
              <AddRepository projects={ws.projects} className={solid} />
              {scope && others > 0 && (
                <button onClick={() => setAllOwners(true)} className={small}>
                  Show all owners ({others})
                </button>
              )}
            </div>
          </div>
        </section>
      ) : (
        <RepoList repos={repos} info={info} home={home} projects={ws.projects} onAdd={add} />
      )}
    </CodeShell>
  );
}

function RepoList({ repos, info, home, projects, onAdd }: { repos: Repo[]; info: CodeInfo; home: Map<string, WorkspaceProject>; projects: WorkspaceProject[]; onAdd: (r: Repo, p: WorkspaceProject) => void }) {
  const { copied, copy } = useCopy();
  const s = info.stats;
  return (
    <section className={`${sheet} arrive mt-6`}>
      <div className="flex h-10 items-center gap-2 px-3.5">
        <h2 className="text-[12.5px] font-semibold tracking-[-0.015em]">
          {repos.length} {repos.length === 1 ? "repository" : "repositories"}
        </h2>
        {(s.merges_today > 0 || s.queue_depth > 0) && (
          <span className="ml-auto truncate font-mono text-[10.5px] text-subtle">
            {formatCount(s.merges_today)} {s.merges_today === 1 ? "merge" : "merges"} today · {formatMergeRate(s.merges_per_s)}
            {s.queue_depth > 0 && ` · ${formatCount(s.queue_depth)} waiting to land`}
          </span>
        )}
      </div>
      <ul className="border-t border-line p-1.5">
        {repos.map((r) => {
          const project = home.get(r.full_name);
          return (
            <li key={r.id} className="group flex items-center gap-1 rounded-lg transition-colors duration-150 hover:bg-fg/[0.04]">
              <Link href={`/dashboard/code/${r.full_name}`} className="flex min-w-0 flex-1 items-center gap-2.5 rounded-lg px-2 py-1.5">
                <RepoMark github={!!r.github} />
                <span className="min-w-0 flex-[1.4] leading-tight">
                  <span className="flex items-center gap-1.5 text-[12.5px] font-medium">
                    <span className="truncate">
                      <span className="text-muted">{r.owner}/</span>
                      {r.name}
                    </span>
                    {r.visibility === "private" && <Lock className="size-3 shrink-0 text-subtle" aria-label="private" />}
                  </span>
                  <span className="block truncate text-[11px] text-subtle">
                    {r.description ?? (
                      <span className="font-mono text-[10.5px]">
                        {r.default_branch} @ {r.head ? shortId(r.head) : "empty"}
                      </span>
                    )}
                  </span>
                </span>
                <span className="min-w-0 flex-1 truncate font-mono text-[10.5px] text-subtle max-md:hidden">
                  {r.import?.state === "importing" ? (
                    <span className="text-muted">
                      <span className="shimmer">importing</span> {formatCount(r.import.commits)}
                      {r.import.total ? ` / ${formatCount(r.import.total)}` : ""} commits
                    </span>
                  ) : (
                    <>
                      {r.stats.open_changes} open {r.stats.open_changes === 1 ? "change" : "changes"} · {r.stats.open_work} work {r.stats.open_work === 1 ? "item" : "items"}
                    </>
                  )}
                </span>
              </Link>
              <span className="hidden shrink-0 group-hover:block focus-within:block max-md:!hidden">
                <CopyButton id={r.id} text={cloneCommand(r)} copied={copied} onCopy={copy} />
              </span>
              <span className="flex w-40 shrink-0 justify-end pr-1.5 max-sm:w-auto">
                {project ? (
                  <Link
                    href={`/dashboard/projects/${project.id}`}
                    title={`On ${project.name}'s canvas`}
                    className="flex h-6 min-w-0 items-center gap-1.5 rounded-md px-1.5 text-[11.5px] text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg"
                  >
                    <ProjectIcon project={project} className="size-4" />
                    <span className="truncate">{project.name}</span>
                  </Link>
                ) : (
                  <ProjectMenu
                    projects={projects}
                    label="Add to a project"
                    className="flex h-6 items-center gap-1 rounded-md border border-dashed border-line-3 px-1.5 text-[11.5px] text-muted transition-colors hover:border-line-3 hover:text-fg"
                    onPick={(p) => onAdd(r, p)}
                  />
                )}
              </span>
            </li>
          );
        })}
      </ul>
    </section>
  );
}

/** "Add repository": to the project it's for. One project, and it goes straight to its sheet; none, and a project comes first. */
function AddRepository({ projects, className }: { projects: WorkspaceProject[]; className: string }) {
  const label = (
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
  return <ProjectMenu projects={projects} label={label} className={className} href={(p) => `/dashboard/projects/${p.id}?add=repo`} />;
}

/**
 * A button that asks which project: its menu lists them (each a link with `href`, or a press with
 * `onPick`), then a new one. With no project yet, the button opens New project itself.
 */
function ProjectMenu({
  projects,
  label,
  className,
  href,
  onPick,
}: {
  projects: WorkspaceProject[];
  label: React.ReactNode;
  className: string;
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
    <span ref={root} className="relative" onKeyDown={walkArrows}>
      <button type="button" onClick={() => setOpen((o) => !o)} aria-expanded={open} aria-haspopup="menu" className={className}>
        {label}
        <ChevronDown className="size-3.5 opacity-60" />
      </button>
      {open && (
        <span role="menu" className="rise absolute top-full right-0 z-30 mt-1.5 block w-56 rounded-xl border border-line-2 bg-popover p-1 text-left font-normal text-fg shadow-pop inset-shadow-highlight">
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
