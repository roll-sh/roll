/**
 * Adding a project (docs/code/agents.md, "Projects"): one dialog wherever it starts (a machine
 * card's +, a machine's folded projects, ⌘K, the launcher, the empty states), T3's add-project
 * feel (`CommandPaletteAddProject.tsx`, `AddProjectToMachineDialog.tsx`): it grows out of what
 * opened it, picks the machine when there's a choice, and puts everything in one searchable list:
 * the owner's roll code repos (cloned: `project.add` with `clone`), the person's own GitHub repos
 * (through their authorization of roll's GitHub App, docs/code/http-api.md "GitHub": imported as a
 * roll repo, then cloned), a new roll code repo by the name typed (`POST
 * …/machines/{machine}/projects`), a repository from any other host (the dashboard's own Connect a
 * repository, `ConnectFlow`: imported as a roll repo, then cloned, as GitHub's are), and a folder
 * already on the machine (`fs.list`; not on a sandbox, where nothing is but what roll cloned).
 * What's slow shows its steps with their time; it ends on the project, with "Start an agent" and
 * "Open settings".
 *
 * Auto-pull is offered right here (project settings): on for a fresh clone, which nobody edits
 * on its default branch, off for a folder that is someone's working checkout.
 */

import { ArrowUpRight, BookMarked, Check, ChevronLeft, ChevronRight, Folder, FolderOpen, Link2, Lock, Plus, Search } from "lucide-react";
import { Fragment, lazy, Suspense, useEffect, useId, useMemo, useRef, useState, type ReactNode } from "react";
import { cloneLabel, commandId, expectOk, machineState, NO_SETTINGS, reachable, type FsEntry, type Machine, type Project } from "@/lib/agents-api";
import { hideAgents, setAgentsView } from "@/lib/agents-surface";
import type { ProjectChoice, RepoChoice, RepoGroup } from "@/lib/agents-services";
import { Portrait } from "../repo/avatar";
import { Link } from "@/components/link";
import { ProjectIcon as RollProjectIcon } from "../workspace/project-icon";
import { ApiError, type GithubRepoChoice, type GithubRepoList } from "@/lib/code-api";
import type { RepoPick } from "@/lib/project-repos";
import { GitHubMark } from "../code/shared";
import { btn, input, primary } from "../ui";
import { MachineIcon, ProjectIcon } from "./identity";
import { machineOptions } from "./machine-options";
import { roleMachine } from "@/lib/machine-roles";
import { Steps } from "./project-actions";
import { shortPath } from "./shared";
import { ADD_MACHINE_EVENT } from "./settings-ui";
import { Select, Switch } from "./ui";
import { SlidePages } from "./slide-pages";
import { Dialog } from "./ui/dialog";
import { useAddedProject, useAgents } from "./use-agents";

/** A roll code repo name: what the server takes (letters, digits, `.`, `_`, `-`; not starting with a dot). */
export function repoNameProblem(name: string): string | null {
  const n = name.trim();
  if (!n) return null;
  if (/\s/.test(n)) return "No spaces: use - or _ instead.";
  if (n.length > 100) return "At most 100 characters.";
  if (!/^[A-Za-z0-9_-][A-Za-z0-9._-]*$/.test(n)) return "Letters, digits, . _ and - only, not starting with a dot.";
  if (n.endsWith(".git")) return "Leave off .git.";
  return null;
}

/** The project already at a path on a machine, if one is. */
function projectAt(projects: Iterable<{ machine: string; value: Project }>, machine: string, path: string): Project | undefined {
  const norm = (p: string) => p.replace(/\/+$/, "") || "/";
  for (const r of projects) if (r.machine === machine && norm(r.value.path) === norm(path)) return r.value;
  return undefined;
}

/**
 * The dialog: `machine` preselects one (else the first, else a pick). Every machine a command
 * reaches is listed, a sandbox that's asleep or still starting too: what's added there wakes it
 * and waits for it (the relay holds the command). One that's offline isn't, and the dialog says
 * so rather than adding to another.
 */
export function AddProjectDialog({ open, onExited, machine, onClose }: { open: boolean; onExited?: () => void; machine: string | null; onClose: () => void }) {
  const { client } = useAgents();
  const machines = useMemo(
    () =>
      [...client.data.machines.values()]
        .map((r) => r.value)
        .filter((m) => reachable(m))
        .sort((a, b) => Number(b.online) - Number(a.online) || a.name.localeCompare(b.name)),
    [client.data.machines],
  );
  const [picked, setPicked] = useState<string | null>(null);
  const wanted = picked ?? machine;
  // None asked for: the Development machine (docs/code/agents.md, "Roles"), else the first.
  const dev = roleMachine(client.data, "development");
  const m = wanted ? machines.find((x) => x.id === wanted) : (machines.find((x) => x.id === dev?.id) ?? machines[0]);
  const offline = wanted && !m ? client.data.machines.get(wanted)?.value : undefined;
  const [added, setAdded] = useState<string | null>(null);
  const project = useAddedProject(added);
  const state = m ? machineState(m) : null;
  return (
    <Dialog
      open={open}
      onExited={onExited}
      onClose={onClose}
      title={project?.clone_status ? "Adding a project" : project ? "Project added" : "Add a project"}
      lead={project ? undefined : m ? `Agents work in a project: one of your roll projects or repos cloned onto ${m.name}, a new repo${m.sandbox ? "" : ", or a folder already there"}.` : undefined}
    >
      {/* The form gives way to where it ended (and back, for another), sliding; the dialog eases to fit. */}
      <SlidePages page={project && m ? "added" : m ? "form" : "none"} direction={project ? 1 : -1}>
      {project && m ? (
        <Added project={project} machine={m} onClose={onClose} onAnother={() => setAdded(null)} />
      ) : !m ? (
        <NoMachine offline={offline} others={machines.length} onPick={() => setPicked(machines[0]?.id ?? null)} onClose={onClose} />
      ) : (
        <div className="space-y-3">
          {machines.length > 1 && (
            <div className="flex items-center gap-2">
              <span className="shrink-0 text-[12px] text-muted">On</span>
              <Select
                label="Machine"
                className="min-w-0 flex-1"
                value={m.id}
                onChange={setPicked}
                options={machineOptions(machines, (x) => ({ hint: x.online ? (x.sandbox ? "sandbox" : x.info?.os) : `sandbox · ${machineState(x)}` }))}
              />
            </div>
          )}
          {state !== "online" && (
            <p className="rounded-lg border border-line bg-bg px-3 py-2 text-[12px] text-muted">
              {m.name} is {state}. {state === "asleep" || state === "stopped" ? "Adding a project wakes it" : "What you add goes to it once it's up"}: that can take a minute.
            </p>
          )}
          <AddProjectForm key={m.id} machine={m} onAdded={setAdded} />
        </div>
      )}
      </SlidePages>
    </Dialog>
  );
}

/** No machine to add to: the one asked for is offline (another can be picked), or there's none. */
function NoMachine({ offline, others, onPick, onClose }: { offline: Machine | undefined; others: number; onPick: () => void; onClose: () => void }) {
  return (
    <div className="space-y-3">
      <p className="text-[12.5px] text-muted">
        {offline ? (
          <>
            {offline.name} is offline. Run <code className="font-mono text-fg">roll agent up</code> on it, then add the project.
          </>
        ) : (
          "Projects live on a machine: your own computer with roll agent up, or a sandbox roll runs for you."
        )}
      </p>
      <div className="flex flex-wrap items-center gap-2">
        {offline && others > 0 ? (
          <button type="button" className={primary} autoFocus onClick={onPick}>
            Add it to another machine
          </button>
        ) : (
          <button
            type="button"
            className={primary}
            autoFocus
            onClick={() => {
              onClose();
              window.dispatchEvent(new Event(ADD_MACHINE_EVENT));
            }}
          >
            <Plus className="size-3.5" /> Add a machine
          </button>
        )}
      </div>
    </div>
  );
}

/** Where it ended: the project, and what to do next. */
function Added({ project, machine, onClose, onAnother }: { project: Project; machine: Machine; onClose: () => void; onAnother: () => void }) {
  const { startNew, client } = useAgents();
  const [retryError, setRetryError] = useState("");
  const where = project.repo ? `${project.repo.owner}/${project.repo.repo}` : shortPath(project.path, machine.info?.home);
  return (
    <div className="space-y-4" role="status">
      <div className="flex items-center gap-3 rounded-xl border border-line bg-panel px-3 py-3">
        <ProjectIcon project={project} className="size-8" />
        <span className="min-w-0 flex-1">
          <span className="block truncate text-[14px] font-[590] tracking-[-0.01em]">{project.name}</span>
          <span className="flex items-center gap-1.5 truncate font-mono text-[11px] text-subtle">
            <MachineIcon machine={machine} className="size-3" /> {machine.name} · {where}
          </span>
        </span>
        {project.clone_status ? (
          <span className={`shrink-0 text-[12px] ${project.clone_status.status === "failed" ? "text-danger" : "text-accent"}`}>{cloneLabel(project.clone_status)}</span>
        ) : (
          <Check className="size-4 shrink-0 text-ok" aria-label="Added" />
        )}
      </div>
      <div className="flex flex-wrap items-center gap-2">
        {project.clone_status?.status === "failed" && project.repo && (
          <button type="button" className={primary} onClick={() => {
            setRetryError("");
            void client.run(machine.id, { type: "project.add", path: project.path, clone: project.repo!, background: true }, "created")
              .catch((e: Error) => setRetryError(e.message));
          }}>Try again</button>
        )}
        {retryError && <span role="alert" className="text-[12px] text-danger">{retryError}</span>}
        {!project.clone_status && startNew && reachable(machine) && (
          <button
            type="button"
            autoFocus
            className={primary}
            onClick={() => {
              onClose();
              startNew(project.id);
            }}
          >
            <Plus className="size-3.5" /> Start an agent
          </button>
        )}
        <button
          type="button"
          className={btn}
          onClick={() => {
            onClose();
            setAgentsView({ kind: "settings", target: `p:${project.id}` });
          }}
        >
          Open settings
        </button>
        <button type="button" onClick={onAnother} className="ml-auto text-[12px] text-subtle transition-colors hover:text-fg">
          Add another
        </button>
      </div>
    </div>
  );
}

type Page = { at: "pick" } | { at: "folder" } | { at: "new"; name: string };

/** One picker on one machine (a folder and a new repo a page each); `onAdded` gets the project's id (an existing one too). */
function AddProjectForm({ machine, onAdded }: { machine: Machine; onAdded: (project: string) => void }) {
  const { client, services } = useAgents();
  const [page, setPage] = useState<Page>(services ? { at: "pick" } : { at: "folder" });
  const [pull, setPull] = useState<boolean | null>(null);
  const autoPull = pull ?? page.at !== "folder";
  // The project exists once added; turning auto-pull on is best effort (its settings say).
  const added = async (id: string) => {
    onAdded(id);
    const existing = client.data.projects.get(id)?.value.settings;
    if (autoPull && !existing?.auto_pull) {
      void client.send(machine.id, { type: "project.update", project: id, settings: { ...(existing ?? NO_SETTINGS), auto_pull: true } }).catch(() => null);
    }
  };
  const back = services && (
    <button type="button" onClick={() => setPage({ at: "pick" })} className="-ml-1 inline-flex items-center gap-1 rounded-md px-1 py-0.5 text-[12px] text-subtle transition-colors hover:text-fg">
      <ChevronLeft className="size-3.5" /> All repos
    </button>
  );
  return (
    <div className="space-y-3">
      <SlidePages page={page.at} direction={page.at === "pick" ? -1 : 1}>
        {page.at === "pick" ? (
          <Picker machine={machine} onAdded={added} onExisting={onAdded} onFolder={machine.sandbox ? undefined : () => setPage({ at: "folder" })} onNew={(name) => setPage({ at: "new", name })} />
        ) : page.at === "folder" ? (
          <div className="space-y-2">
            {back}
            <DirBrowser machine={machine} onAdded={added} onExisting={onAdded} />
          </div>
        ) : (
          <div className="space-y-2">
            {back}
            <NewRepo machine={machine} onAdded={added} initialName={page.name} onCloneInstead={() => setPage({ at: "pick" })} />
          </div>
        )}
      </SlidePages>
      <label className="flex items-start gap-2 border-t border-line pt-3 text-[12.5px] text-muted" title="You can change it later in the project's settings">
        <Switch size="sm" className="mt-0.5" checked={autoPull} onCheckedChange={setPull} aria-label="Pull merged changes" />
        <span>
          Pull merged changes
          <span className="block text-[11.5px] text-subtle">Fast-forwards the default branch while the checkout has no local changes.</span>
        </span>
      </label>
    </div>
  );
}

interface Step {
  machine: Machine;
  onAdded: (project: string) => void | Promise<void>;
  /** A project that's already there: go to it instead. */
  onExisting?: (project: string) => void;
}

function useAct() {
  const [busy, setBusy] = useState<{ key: string; since: number } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);
  const act = async (key: string, fn: () => Promise<void>) => {
    setBusy({ key, since: Date.now() });
    setError(null);
    try {
      await fn();
    } catch (e) {
      if (alive.current) setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (alive.current) setBusy(null);
    }
  };
  return { busy, error, act };
}

function Problem({ children }: { children: ReactNode }) {
  return (
    <p role="alert" className="text-[12px] text-danger">
      {children}
    </p>
  );
}

/** Pick a directory on the machine (`fs.list`) and add it as a project. */
export function DirBrowser({ machine, onAdded, onExisting }: Step) {
  const { client } = useAgents();
  const { busy, error, act } = useAct();
  const [path, setPath] = useState(machine.info?.home ?? "/");
  const [entries, setEntries] = useState<FsEntry[] | null>(null);
  const [listError, setListError] = useState<string | null>(null);
  const [typed, setTyped] = useState<string | null>(null);
  // A typed path, with ~ for home.
  const resolve = (t: string) => {
    const v = t.trim();
    return v === "~" || v.startsWith("~/") ? `${(machine.info?.home ?? "").replace(/\/$/, "")}${v.slice(1)}` || "/" : v;
  };
  // The list follows what's typed (it waited for Enter): once typing stops, a path is listed.
  useEffect(() => {
    if (typed === null) return;
    const to = resolve(typed);
    if (!to.startsWith("/") || to === path) return;
    const t = setTimeout(() => setPath(to), 350);
    return () => clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [typed]);

  useEffect(() => {
    let live = true;
    setEntries(null);
    setListError(null);
    client
      .run<Extract<Awaited<ReturnType<typeof client.send>>, { type: "entries" }>>(machine.id, { type: "fs.list", path }, "entries")
      .then((r) => live && setEntries(r.entries.filter((e) => e.dir && !e.name.startsWith(".")).sort((a, b) => a.name.localeCompare(b.name))))
      .catch((e: unknown) => {
        if (!live) return;
        setEntries([]);
        setListError(e instanceof Error ? e.message : String(e));
      });
    return () => {
      live = false;
    };
  }, [client, machine.id, path]);

  const up = path.replace(/\/[^/]+\/?$/, "") || "/";
  const join = (name: string) => `${path.replace(/\/$/, "")}/${name}`;
  const existing = projectAt(client.data.projects.values(), machine.id, path);
  const tooWide = path === "/" || path === machine.info?.home;
  return (
    <div className="space-y-2">
      <form
        onSubmit={(e) => {
          e.preventDefault();
          if (typed?.trim()) setPath(resolve(typed));
          setTyped(null);
        }}
      >
        <input
          value={typed ?? shortPath(path, machine.info?.home)}
          onFocus={() => setTyped(path)}
          // Leaving the field keeps what was typed (it went back to the old path, and Add added that one).
          onBlur={() => {
            if (typed?.trim() && resolve(typed).startsWith("/")) setPath(resolve(typed));
            setTyped(null);
          }}
          onChange={(e) => setTyped(e.target.value)}
          aria-label="Directory"
          spellCheck={false}
          className={`${input} w-full font-mono text-[12px]`}
        />
      </form>
      <ul className="h-48 overflow-auto rounded-lg border border-line bg-bg p-1 text-[12.5px]" data-scroll aria-label="Folders">
        {path !== "/" && (
          <li>
            <button type="button" onClick={() => setPath(up)} className="flex w-full items-center gap-1.5 rounded-md px-2 py-1 text-subtle hover:bg-fg/[0.05] hover:text-fg">
              <FolderOpen className="size-3.5" /> ..
            </button>
          </li>
        )}
        {entries === null ? (
          <li className="px-2 py-1 text-subtle">
            <span className="shimmer">Listing…</span>
          </li>
        ) : entries.length === 0 ? (
          <li className="px-2 py-1 text-subtle">{listError ? `Can't list it: ${listError}` : "No folders"}</li>
        ) : (
          entries.map((e) => {
            const there = projectAt(client.data.projects.values(), machine.id, join(e.name));
            return (
              <li key={e.name}>
                <button type="button" onClick={() => setPath(join(e.name))} className="flex w-full items-center gap-1.5 rounded-md px-2 py-1 text-left text-muted hover:bg-fg/[0.05] hover:text-fg">
                  {there ? <ProjectIcon project={there} className="size-3.5" /> : <Folder className="size-3.5 text-subtle" />}
                  <span className="flex-1 truncate">{e.name}</span>
                  {there && <span className="text-[11px] text-subtle">project</span>}
                  <ChevronRight className="size-3 text-subtle" />
                </button>
              </li>
            );
          })
        )}
      </ul>
      {existing ? (
        <p className="flex items-center gap-2 text-[12px] text-muted">
          <span className="min-w-0 flex-1 truncate">
            Already a project: <span className="text-fg">{existing.name}</span>
          </span>
          <button type="button" className={btn} onClick={() => onExisting?.(existing.id)}>
            Go to it
          </button>
        </p>
      ) : (
        <div className="flex items-center gap-2">
          <button
            type="button"
            disabled={busy !== null || listError !== null || tooWide}
            onClick={() =>
              act("add", async () => {
                const r = await client.run<{ type: "created"; id: string }>(machine.id, { type: "project.add", path }, "created");
                await onAdded(r.id);
              })
            }
            className={primary}
          >
            {busy ? <span className="shimmer">Adding…</span> : `Add ${path.split("/").filter(Boolean).at(-1) ?? "this folder"}`}
          </button>
          {tooWide && <span className="text-[11.5px] text-subtle">Pick the project&apos;s own folder.</span>}
        </div>
      )}
      {error && <Problem>{error}</Problem>}
    </div>
  );
}

/** Where a GitHub authorization comes back to, and the machine whose dialog it reopens. */
const RETURN_TO = "/dashboard/agents";
const REOPEN_KEY = "roll:agents:add-project";

const GITHUB_ERRORS: Record<string, string> = {
  denied: "GitHub wasn't authorized.",
  state: "That GitHub sign-in expired or was started in another browser: connect again.",
  github: "GitHub didn't answer: try again.",
  sealing: "roll couldn't keep the authorization: try again.",
};
/** Why the last GitHub connection didn't happen, shown once by the reopened dialog. */
let githubProblem: string | null = null;

/**
 * After connecting GitHub (it comes back with `github=connected`, or `github=error&reason=…`):
 * the dialog that sent the person there, open again on its machine, and the address tidied.
 */
export function reopenAfterGithub(open: (machine: string | null) => void) {
  try {
    const url = new URL(window.location.href);
    const outcome = url.searchParams.get("github");
    if (outcome) {
      if (outcome === "error") githubProblem = GITHUB_ERRORS[url.searchParams.get("reason") ?? ""] ?? "Connecting GitHub didn't finish.";
      url.searchParams.delete("github");
      url.searchParams.delete("reason");
      window.history.replaceState(window.history.state, "", url);
    }
    const machine = sessionStorage.getItem(REOPEN_KEY);
    if (machine === null) return;
    sessionStorage.removeItem(REOPEN_KEY);
    open(machine || null);
  } catch {
    // No storage (a private window): nothing to reopen.
  }
}

type Github =
  | { at: "none" }
  | { at: "loading" }
  | { at: "disconnected" }
  | { at: "connected"; login: string; list: GithubRepoList | null; error: string | null };

/** The person's GitHub: whether it's connected, and the repos it reaches matching `q` (asked again as it's typed). */
function useGithub(owner: string, q: string): [Github, () => void] {
  const { services } = useAgents();
  const github = services?.github;
  const [state, setState] = useState<Github>(github ? { at: "loading" } : { at: "none" });
  const [tick, setTick] = useState(0);
  useEffect(() => {
    if (!github) return;
    let live = true;
    github.me(owner).then(
      (me) => live && setState(me.enabled === false ? { at: "none" } : me.connected ? { at: "connected", login: me.login, list: null, error: null } : { at: "disconnected" }),
      () => live && setState({ at: "none" }),
    );
    return () => {
      live = false;
    };
  }, [github, owner, tick]);
  const login = state.at === "connected" ? state.login : null;
  useEffect(() => {
    if (!github || !login) return;
    let live = true;
    const t = setTimeout(
      () =>
        github.repos(owner, q.trim() || undefined).then(
          (list) => live && setState((s) => (s.at === "connected" ? { ...s, list, error: null } : s)),
          (e: unknown) => {
            if (!live) return;
            // Expired or revoked on GitHub: connect again.
            if (e instanceof ApiError && e.status === 409) setState({ at: "disconnected" });
            else setState((s) => (s.at === "connected" ? { ...s, error: e instanceof Error ? e.message : String(e) } : s));
          },
        ),
      q ? 250 : 0,
    );
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [github, owner, login, q, tick]);
  return [state, () => setTick((n) => n + 1)];
}

type Progress = { steps: string[]; now: number; since: number; note?: string; into?: string };

/** The dashboard's Connect a repository, loaded when someone opens it (it brings the hosts' forms). */
const ConnectFlow = lazy(() => import("../workspace/repo-picker").then((m) => ({ default: m.ConnectFlow })));

/** What a pick from another host is called, for the steps. */
const pickLabel = (p: RepoPick) => (p.type === "host" ? p.repo.path : p.type === "git" ? p.url.replace(/^https:\/\//, "") : "the repository");

/**
 * One list of everything that can become a project: the roll projects holding repos the viewer
 * reaches, then the roll code repos by owner (the machine's owner's, then each of the viewer's
 * orgs', like a laptop cloning its person's org's repos; docs/code/agents.md), then the person's
 * GitHub repos (imported as a roll repo, then cloned), then a new repo by the name typed, or a
 * folder already on the machine (not on a sandbox: nothing is there but what roll cloned).
 */
function Picker({ machine, onAdded, onExisting, onFolder, onNew }: Step & { onFolder?: () => void; onNew: (name: string) => void }) {
  const { client, owner, services } = useAgents();
  const { error, act } = useAct();
  const [progress, setProgress] = useState<Progress | null>(null);
  const [query, setQuery] = useState("");
  const [groups, setGroups] = useState<RepoGroup[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  // The person's roll projects holding repos they reach: listed first, each with its page.
  const [projects, setProjects] = useState<ProjectChoice[]>([]);
  const [opened, setOpened] = useState<string | null>(null);
  const [github, recheck] = useGithub(owner, query);
  const [connecting, setConnecting] = useState(false);
  // Connecting a repository from another host, in the list's place.
  const [hosts, setHosts] = useState(false);
  const [problem] = useState(() => {
    const p = githubProblem;
    githubProblem = null;
    return p;
  });
  // One id per repo picked: a retry of the same clone gets the daemon's receipt.
  const [ids] = useState(() => new Map<string, string>());
  useEffect(() => {
    let live = true;
    if (services)
      (services.repoGroups ? services.repoGroups(owner) : services.repos(owner).then((repos): RepoGroup[] => [{ owner, org: false, repos }]))
        .then((g) => live && setGroups(g))
        .catch((e: Error) => live && setLoadError(e.message));
    // A project list that can't be read leaves the repos as they are.
    services
      ?.projects?.(owner)
      .then((p) => live && setProjects(p))
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [services, owner]);

  const words = query.trim().toLowerCase();
  const all = (groups ?? []).flatMap((g) => g.repos);
  const byName = new Map(all.map((r) => [r.full_name.toLowerCase(), r]));
  // A project lists the repos the viewer reaches here; one with none of them isn't listed.
  const reached = projects.map((p) => ({ ...p, repos: p.repos.filter((r) => byName.has(r.toLowerCase())) })).filter((p) => p.repos.length > 0);
  const inProject = new Set(reached.flatMap((p) => p.repos.map((r) => r.toLowerCase())));
  const repoOf = (full: string): RepoChoice => byName.get(full.toLowerCase())!;
  const shownProjects = reached.filter((p) => p.name.toLowerCase().includes(words) || p.repos.some((r) => r.toLowerCase().includes(words)));
  // Each owner's repos not in a project above, matching what's typed (`roll/` finds all of roll's).
  const shownGroups = (groups ?? []).map((g) => ({
    ...g,
    repos: g.repos.filter((r) => r.full_name.toLowerCase().includes(words) && !inProject.has(r.full_name.toLowerCase())),
  }));
  const own = shownGroups[0]?.repos ?? [];
  const others = shownGroups.slice(1).filter((g) => g.repos.length > 0 || (g.closed && (!words || g.owner.toLowerCase().includes(words))));
  const names = new Set(all.map((r) => r.full_name.toLowerCase()));
  // A repo made the owner's here (imported, connected) joins their group.
  const addOwn = (repo: RepoChoice) =>
    setGroups((gs) => {
      const [first, ...rest] = gs ?? [{ owner, org: false, repos: [] }];
      return [{ ...first, repos: [repo, ...first.repos.filter((x) => x.full_name !== repo.full_name)] }, ...rest];
    });
  // A GitHub repo already imported as one of the owner's shows once: as that roll repo.
  const fromGithub =
    github.at === "connected" ? (github.list?.repos ?? []).filter((r) => !(r.connected_repo && names.has(r.connected_repo.toLowerCase())) && r.full_name.toLowerCase().includes(words)) : [];
  const typedName = query.trim();
  const canCreate = typedName.length > 0 && !repoNameProblem(typedName) && !names.has(`${owner}/${typedName}`.toLowerCase());
  const here = (o: string, name: string) => [...client.data.projects.values()].find((p) => p.machine === machine.id && p.value.repo?.owner === o && p.value.repo.repo === name)?.value;

  const clone = async (o: string, name: string) => {
    const key = `${o}/${name}`;
    if (!ids.has(key)) ids.set(key, commandId());
    const reply = await client.send(machine.id, { type: "project.add", path: "", background: true, clone: { owner: o, repo: name } }, ids.get(key));
    await onAdded(expectOk<{ type: "created"; id: string }>(reply, "created").id);
  };
  const pickRepo = (r: RepoChoice) => {
    const there = here(r.owner, r.name);
    if (there) return onExisting?.(there.id);
    setProgress({ steps: [`Clone ${r.full_name} onto ${machine.name}`, "Add it as a project"], now: 0, since: Date.now(), into: r.owner });
    void act(r.full_name, () => clone(r.owner, r.name)).finally(() => setProgress(null));
  };
  const pickGithub = (r: GithubRepoChoice) => {
    const gh = services?.github;
    if (!gh) return;
    setProgress({ steps: [`Import ${r.full_name} from GitHub as ${owner}/${r.name}`, `Clone it onto ${machine.name}`, "Add it as a project"], now: 0, since: Date.now() });
    void act(r.full_name, async () => {
      const repo = await gh.import(owner, r, (p) =>
        setProgress((was) => was && { ...was, note: p.total ? `${p.commits.toLocaleString()} of ${p.total.toLocaleString()} commits` : `${p.commits.toLocaleString()} commits so far` }),
      );
      addOwn(repo);
      setProgress((p) => p && { ...p, now: 1, since: Date.now(), note: undefined });
      await clone(repo.owner, repo.name);
    }).finally(() => setProgress(null));
  };
  const pickHost = (p: RepoPick) => {
    const make = services?.hosts?.make;
    if (!make) return;
    setHosts(false);
    const label = pickLabel(p);
    setProgress({ steps: [`Import ${label} as one of ${owner}'s repos`, `Clone it onto ${machine.name}`, "Add it as a project"], now: 0, since: Date.now() });
    void act(label, async () => {
      const repo = await make(owner, p, (i) =>
        setProgress((was) => was && { ...was, note: i.total ? `${i.commits.toLocaleString()} of ${i.total.toLocaleString()} commits` : `${i.commits.toLocaleString()} commits so far` }),
      );
      addOwn(repo);
      const there = here(repo.owner, repo.name);
      if (there) return onExisting?.(there.id);
      setProgress((was) => was && { ...was, now: 1, since: Date.now(), note: undefined });
      await clone(repo.owner, repo.name);
    }).finally(() => setProgress(null));
  };
  const connect = () => {
    const gh = services?.github;
    if (!gh) return;
    setConnecting(true);
    void act("connect", async () => {
      const { url } = await gh.connect(owner, RETURN_TO);
      try {
        sessionStorage.setItem(REOPEN_KEY, machine.id);
      } catch {
        // No storage: the person opens the dialog again themselves.
      }
      window.location.assign(url);
    }).finally(() => setConnecting(false));
  };
  // A project with one repo clones it; one with several opens to them.
  const pickProject = (p: ProjectChoice) => {
    if (p.repos.length === 1) return pickRepo(repoOf(p.repos[0]));
    setOpened((o) => (o === p.id ? null : p.id));
  };
  // Enter takes the first thing listed.
  const first = (): (() => void) | null => {
    if (shownProjects[0]) return () => pickProject(shownProjects[0]);
    const repo = own[0] ?? others.find((g) => g.repos.length)?.repos[0];
    if (repo) return () => pickRepo(repo);
    const g = fromGithub.find((r) => r.can_import);
    if (g) return () => pickGithub(g);
    if (canCreate) return () => onNew(typedName);
    return null;
  };

  if (progress)
    return (
      <div className="space-y-3 py-1">
        <Steps
          steps={progress.steps.map((label, i) => ({
            label: i === progress.now && progress.note ? `${label} (${progress.note})` : label,
            state: i < progress.now ? "done" : i === progress.now ? "now" : "next",
            since: i === progress.now ? progress.since : undefined,
          }))}
        />
        <p className="font-mono text-[11px] text-subtle">into {shortPath(`${machine.info?.home ?? "~"}/roll/${progress.into ?? owner}/…`, machine.info?.home)}</p>
      </div>
    );

  if (hosts)
    return (
      <Suspense fallback={<div className="h-72 rounded-lg border border-line bg-bg" aria-busy />}>
        <ConnectFlow owner={owner} onPick={pickHost} onExit={() => setHosts(false)} className="h-72 overflow-hidden rounded-lg border border-line bg-bg" />
      </Suspense>
    );

  const row = "flex w-full items-center gap-2.5 rounded-md px-2 py-1.5 text-left transition-colors hover:bg-fg/[0.05] focus-visible:bg-fg/[0.05] focus-visible:outline-none disabled:opacity-45 disabled:hover:bg-transparent";
  const heading = "px-2 pt-2.5 pb-1 text-[11px] font-medium text-subtle first:pt-1";
  // Several owners: each heads its repos with its name and mark.
  const multi = (groups?.length ?? 0) > 1;
  const repoRow = (r: RepoChoice) => {
    const there = here(r.owner, r.name);
    return (
      <li key={r.full_name}>
        <button type="button" onClick={() => pickRepo(r)} className={row}>
          {r.visibility === "private" ? <Lock className="size-3.5 shrink-0 text-subtle" /> : <BookMarked className="size-3.5 shrink-0 text-subtle" />}
          <span className="min-w-0 flex-1">
            <span className="block truncate">{r.name}</span>
            {r.description && <span className="block truncate text-[11px] text-subtle">{r.description}</span>}
          </span>
          <span className="shrink-0 text-[11px] text-subtle">{there ? `On ${machine.name}` : "Clone"}</span>
        </button>
      </li>
    );
  };
  return (
    <div className="space-y-2">
      <form
        onSubmit={(e) => {
          e.preventDefault();
          first()?.();
        }}
      >
        <label className="flex items-center gap-2 rounded-lg border border-line-2 bg-bg px-2.5 py-2 transition-colors focus-within:border-accent/50">
          <Search className="size-3.5 shrink-0 text-subtle" />
          <input
            autoFocus
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder={github.at === "connected" ? "Search your projects, roll and GitHub repos, or name a new one" : reached.length ? "Search your projects and repos, or name a new one" : "Search your repos, or name a new one"}
            aria-label="Find a repo"
            spellCheck={false}
            className="min-w-0 flex-1 bg-transparent text-[13px] outline-none placeholder:text-subtle"
          />
        </label>
      </form>
      <ul className="h-64 overflow-auto rounded-lg border border-line bg-bg p-1 text-[12.5px]" data-scroll aria-label="Repos">
        {shownProjects.length > 0 && (
          <>
            <li role="presentation" className={heading}>
              Projects
            </li>
            {shownProjects.map((p) => {
              const one = p.repos.length === 1;
              const there = one ? here(...(p.repos[0].split("/") as [string, string])) : undefined;
              const open = opened === p.id;
              return (
                <li key={p.id}>
                  <div className="group/project flex items-center">
                    <button type="button" onClick={() => pickProject(p)} aria-expanded={one ? undefined : open} className={row}>
                      <RollProjectIcon project={p} className="size-5" />
                      <span className="min-w-0 flex-1">
                        <span className="block truncate">{p.name}</span>
                        <span className="block truncate font-mono text-[11px] text-subtle">{p.repos.map((r) => r.split("/")[1]).join(" · ")}</span>
                      </span>
                      <span className="flex shrink-0 items-center gap-0.5 text-[11px] text-subtle">
                        {one ? (there ? `On ${machine.name}` : "Clone") : `${p.repos.length} repos`}
                        {!one && <ChevronRight className={`size-3.5 transition-transform duration-200 motion-reduce:transition-none ${open ? "rotate-90" : ""}`} />}
                      </span>
                    </button>
                    <Link
                      href={`/dashboard/projects/${p.id}`}
                      onClick={() => hideAgents()}
                      title={`Open ${p.name}'s page`}
                      aria-label={`Open ${p.name}'s page`}
                      className="ml-0.5 grid size-7 shrink-0 place-items-center rounded-md text-subtle opacity-60 transition-[opacity,background-color,color] group-hover/project:opacity-100 hover:bg-fg/[0.06] hover:text-fg focus-visible:opacity-100"
                    >
                      <ArrowUpRight className="size-3.5" />
                    </Link>
                  </div>
                  {open && (
                    <ul className="fade-in mb-1 ml-[1.15rem] border-l border-line pl-1.5">
                      {p.repos.map((full) => {
                        const r = repoOf(full);
                        const at = here(r.owner, r.name);
                        return (
                          <li key={full}>
                            <button type="button" onClick={() => pickRepo(r)} className={row}>
                              {r.visibility === "private" ? <Lock className="size-3.5 shrink-0 text-subtle" /> : <BookMarked className="size-3.5 shrink-0 text-subtle" />}
                              <span className="min-w-0 flex-1">
                                <span className="block truncate">{r.name}</span>
                                {r.description && <span className="block truncate text-[11px] text-subtle">{r.description}</span>}
                              </span>
                              <span className="shrink-0 text-[11px] text-subtle">{at ? `On ${machine.name}` : "Clone"}</span>
                            </button>
                          </li>
                        );
                      })}
                    </ul>
                  )}
                </li>
              );
            })}
          </>
        )}
        {(!multi || own.length > 0 || !words || others.length === 0) && (
          <li role="presentation" className={`${heading} flex items-center gap-1.5`}>
            {multi && <Portrait name={groups![0].owner} org={groups![0].org} size={14} />}
            {multi ? groups![0].owner : reached.length ? "Other repos on roll" : `${owner} on roll`}
          </li>
        )}
        {loadError ? (
          <li className="px-2 py-1 text-danger">{loadError}</li>
        ) : groups === null ? (
          <li className="px-2 py-1.5 text-subtle">
            <span className="shimmer">Loading repos…</span>
          </li>
        ) : own.length === 0 ? (
          (!multi || !words || others.length === 0) && (
            <li className="px-2 py-1.5 text-subtle">{!groups[0]?.repos.length ? "No repos yet." : words ? `No repo matches “${query}”.` : "Every repo is in a project above."}</li>
          )
        ) : (
          own.map(repoRow)
        )}
        {others.map((g) => (
          <Fragment key={g.owner}>
            <li role="presentation" className={`${heading} flex items-center gap-1.5`}>
              <Portrait name={g.owner} org size={14} />
              {g.owner}
            </li>
            {g.closed ? <li className="px-2 pb-1 text-[11.5px] text-subtle">{g.closed}</li> : g.repos.map(repoRow)}
          </Fragment>
        ))}
        {github.at !== "none" && (
          <li role="presentation" className={`${heading} flex items-center gap-1.5`}>
            <GitHubMark className="size-3" />
            <span className="flex-1">{github.at === "connected" ? `GitHub · ${github.login}` : "GitHub"}</span>
            {github.at === "connected" && github.list?.install_url && (
              <a href={github.list.install_url} target="_blank" rel="noopener noreferrer" className="font-normal text-subtle underline-offset-2 hover:text-fg hover:underline">
                Choose repos
              </a>
            )}
          </li>
        )}
        {github.at === "loading" ? (
          <li className="px-2 py-1.5 text-subtle">
            <span className="shimmer">Checking GitHub…</span>
          </li>
        ) : github.at === "disconnected" ? (
          <li>
            <button type="button" onClick={connect} disabled={connecting} className={row}>
              <GitHubMark className="size-3.5 shrink-0" />
              <span className="min-w-0 flex-1">
                <span className="block">{connecting ? <span className="shimmer">Opening GitHub…</span> : "Connect GitHub"}</span>
                <span className={`block truncate text-[11px] ${problem ? "text-danger" : "text-subtle"}`}>{problem ?? "Pick from your own repos and your organizations'."}</span>
              </span>
              <ChevronRight className="size-3.5 shrink-0 text-subtle" />
            </button>
          </li>
        ) : github.at === "connected" ? (
          github.error ? (
            <li className="flex items-center gap-2 px-2 py-1.5 text-danger">
              <span className="min-w-0 flex-1">{github.error}</span>
              <button type="button" onClick={recheck} className="shrink-0 text-[11.5px] text-muted hover:text-fg">
                Try again
              </button>
            </li>
          ) : github.list === null ? (
            <li className="px-2 py-1.5 text-subtle">
              <span className="shimmer">Loading GitHub repos…</span>
            </li>
          ) : github.list.installations.length === 0 ? (
            <li className="px-2 py-1.5 text-subtle">
              roll isn&apos;t on any of your GitHub accounts yet.{" "}
              {github.list.install_url && (
                <a href={github.list.install_url} target="_blank" rel="noopener noreferrer" className="text-accent hover:underline">
                  Install it
                </a>
              )}
            </li>
          ) : fromGithub.length === 0 ? (
            <li className="px-2 py-1.5 text-subtle">{words ? `No GitHub repo matches “${query}”.` : "Every GitHub repo it reaches is here already."}</li>
          ) : (
            fromGithub.map((r) => (
              <li key={r.full_name}>
                <button type="button" onClick={() => pickGithub(r)} disabled={!r.can_import} className={row} title={r.can_import ? undefined : "You can't push to it on GitHub, so roll can't keep it in step"}>
                  {r.private ? <Lock className="size-3.5 shrink-0 text-subtle" /> : <BookMarked className="size-3.5 shrink-0 text-subtle" />}
                  <span className="min-w-0 flex-1 truncate">
                    <span className="text-subtle">{r.owner}/</span>
                    {r.name}
                  </span>
                  <span className="shrink-0 text-[11px] text-subtle">{r.can_import ? "Import" : "Read only"}</span>
                </button>
              </li>
            ))
          )
        ) : null}
        {github.at === "connected" && github.list?.truncated && <li className="px-2 py-1 text-[11px] text-subtle">Showing the most recently pushed. Search to find the rest.</li>}
        {services?.hosts && (
          <li>
            <button type="button" onClick={() => setHosts(true)} className={row}>
              <Link2 className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} />
              <span className="min-w-0 flex-1">
                <span className="block truncate">Another host</span>
                <span className="block truncate text-[11px] text-subtle">GitLab, Bitbucket, Gitea, Forgejo, Azure DevOps or any git remote</span>
              </span>
              <ChevronRight className="size-3.5 shrink-0 text-subtle" />
            </button>
          </li>
        )}
        <li role="presentation" className="mx-1 my-1 border-t border-line" />
        <li>
          <button type="button" onClick={() => onNew(canCreate ? typedName : "")} className={row}>
            <Plus className="size-3.5 shrink-0 text-subtle" />
            <span className="min-w-0 flex-1 truncate">
              {canCreate ? (
                <>
                  New repo <span className="font-mono text-fg">{owner}/{typedName}</span>
                </>
              ) : (
                "Start a new repo"
              )}
            </span>
          </button>
        </li>
        {onFolder && (
          <li>
            <button type="button" onClick={onFolder} className={row}>
              <FolderOpen className="size-3.5 shrink-0 text-subtle" />
              <span className="min-w-0 flex-1 truncate">A folder on {machine.name}</span>
              <ChevronRight className="size-3.5 shrink-0 text-subtle" />
            </button>
          </li>
        )}
      </ul>
      {error && <Problem>{error}</Problem>}
    </div>
  );
}

/** Start a new roll code repo and clone it onto the machine as a project, in one step. */
function NewRepo({ machine, onAdded, onCloneInstead, initialName = "" }: Step & { onCloneInstead: () => void; initialName?: string }) {
  const { owner, services, demo } = useAgents();
  const { busy, error, act } = useAct();
  const [name, setName] = useState(initialName);
  const errId = useId();
  const [description, setDescription] = useState("");
  const [priv, setPriv] = useState(true);
  // The idempotency key of this form's create: a retry after a timeout answers the same.
  const [id, setId] = useState(commandId);
  // The owner's repos: a name that's taken would clone that repo (the server takes the one of
  // that name, so a retry finds what it made), and "Project added" said nothing about it.
  const [taken, setTaken] = useState<ReadonlySet<string>>(() => new Set());
  useEffect(() => {
    let live = true;
    services
      ?.repos(owner)
      .then((r) => live && setTaken(new Set(r.map((x) => x.name.toLowerCase()))))
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [services, owner]);
  const exists = taken.has(name.trim().toLowerCase());
  const problem = repoNameProblem(name);
  const valid = name.trim().length > 0 && !problem && !exists;
  if (busy)
    return (
      <Steps
        steps={[
          { label: `Create ${owner}/${name.trim()} and clone it onto ${machine.name}`, state: "now", since: busy.since },
          { label: "Add it as a project", state: "next" },
        ]}
      />
    );
  return (
    <form
      className="space-y-2.5"
      onSubmit={(e) => {
        e.preventDefault();
        if (!services || !valid) return;
        void act("create", async () => {
          const reply = await services.createProject(owner, machine.id, {
            id,
            background: true,
            repo: { name: name.trim(), description: description.trim() || undefined, visibility: priv ? "private" : "public" },
          });
          const created = expectOk<{ type: "created"; id: string }>(reply, "created");
          setId(commandId());
          await onAdded(created.id);
        });
      }}
    >
      {/* GitHub's owner / name: the owner is the handle repos belong to on roll. */}
      <div className={`flex items-stretch overflow-hidden rounded-lg border bg-bg font-mono text-[13px] focus-within:border-accent/50 ${problem || exists ? "border-danger/50" : "border-line-2"}`}>
        <span className="flex shrink-0 items-center border-r border-line bg-fg/[0.03] px-2.5 text-muted" title="Repos belong to your roll handle">
          {owner}
        </span>
        <span className="flex items-center px-1.5 text-subtle">/</span>
        <input
          autoFocus
          value={name}
          onChange={(e) => setName(e.target.value)}
          placeholder="repo-name"
          aria-label="Repo name"
          aria-invalid={!!problem || exists}
          aria-describedby={problem || exists ? errId : undefined}
          spellCheck={false}
          className="min-w-0 flex-1 bg-transparent py-2 pr-2.5 outline-none placeholder:text-subtle"
        />
      </div>
      {problem && <p id={errId} className="text-[11.5px] text-danger">{problem}</p>}
      {!problem && exists && (
        <p className="flex flex-wrap items-center gap-x-2 text-[11.5px] text-danger">
          <span id={errId}>{owner}/{name.trim()} already exists.</span>
          <button type="button" onClick={onCloneInstead} className="font-medium text-accent hover:underline">
            Clone it instead
          </button>
        </p>
      )}
      <input value={description} onChange={(e) => setDescription(e.target.value)} placeholder="Description (optional)" aria-label="Description" className={`${input} w-full text-[12.5px]`} />
      <div className="flex items-center gap-3">
        <label className="flex items-center gap-1.5 text-[12.5px] text-muted">
          <Switch size="sm" checked={priv} onCheckedChange={setPriv} aria-label="Private" /> Private
        </label>
        <button type="submit" disabled={!valid} className={`${primary} ml-auto`}>
          Create and clone
        </button>
      </div>
      {!demo && <p className="text-[11.5px] text-subtle">An empty roll code repo, cloned onto {machine.name}. Agents publish their work to it as pull requests.</p>}
      {error && <Problem>{error}</Problem>}
    </form>
  );
}
