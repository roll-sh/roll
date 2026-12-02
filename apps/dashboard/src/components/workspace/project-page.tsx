import { Bot, Eye, Plus, Settings } from "lucide-react";
import { useLocation, useNavigate } from "@tanstack/react-router";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import type { ResourceKind, WorkspaceProject } from "@/lib/workspace-api";
import { freeSpot, mcpUpstream, missing, resourceKey, service as serviceView, suggestName, type ResourceView } from "@/lib/workspace-resources";
import { manages } from "@/lib/workspace-members";
import { useWorkspace, workspace, type WorkspaceState } from "@/lib/workspace-store";
import { useProjectServices } from "../apps/live";
import { appsApi } from "@/lib/apps-api";
import { FolderDeploy } from "../apps/folder-deploy";
import { ProjectDrift } from "../apps/project-drift";
import { NewServiceSheet } from "../apps/new-service";
import { NewMcpServerSheet } from "./new-mcp-server";
import { NewRepoSheet } from "./new-repo";
import { AppShell } from "../app-shell";
import { SkeletonCrumb } from "../loading";
import { useMarkBusy } from "../mark-state";
import { Board, type Card } from "./board";
import { Inspector, ResourceSheet, StagedSheet } from "./inspector";
import { ProjectAgents, threadsOf, useAgents } from "./agents";
import { AddList } from "./add-list";
import { ProjectIcon } from "./project-icon";
import { ProjectTabs } from "./project-tabs";
import { MissingProject } from "./missing-project";
import { DeployChanges, stagedChanges } from "./deploy-changes";
import { ProjectSettings } from "./project-settings";
import { PreviewsOverlay } from "./previews-overlay";

const btn =
  "flex h-7 items-center gap-1.5 rounded-md border border-line-2 bg-raised px-2.5 text-[12px] font-medium inset-shadow-highlight transition-colors hover:border-line-3";

export type ProjectTab = "canvas" | "previews" | "logs" | "metrics" | "members";

/**
 * `/dashboard/projects/$id`: the project's resources on a canvas, or (`children`, the route's
 * outlet) another of its views under the same header.
 */
export function ProjectPage({ id, tab = "canvas", children }: { id: string; tab?: ProjectTab; children?: ReactNode }) {
  const ws = useWorkspace();
  const project = ws.projects.find((p) => p.id === id);
  if (!project && ws.status === "loading") return <ProjectLoading />;
  if (!project) return <MissingProject crumb="Project" to={(id) => `/dashboard/projects/${id}`} />;
  return (
    <Project key={project.id} ws={ws} project={project} tab={tab}>
      {children}
    </Project>
  );
}

function Project({ ws, project, tab, children }: { ws: WorkspaceState; project: WorkspaceProject; tab: ProjectTab; children?: ReactNode }) {
  const navigate = useNavigate();
  const [selected, setSelected] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
  // Escape in the Add menu gives the keyboard back to the button that opened it.
  const addButton = useRef<HTMLButtonElement>(null);
  const [error, setError] = useState<string | null>(null);
  // `?settings=services` (a service's Settings links here) opens the project's settings there.
  const asked = useLocation({ select: (l) => (l.search as { settings?: string }).settings });
  const [settings, setSettings] = useState(asked === "services");
  // `?add=service` (a tab with nothing to show yet links here) opens the Add menu; `?add=repo`
  // (Home, the list of repositories) opens the repository sheet.
  const askedAdd = useLocation({ select: (l) => (l.search as { add?: string }).add });
  useEffect(() => {
    if (askedAdd === "service") setAdding(true);
  }, [askedAdd]);
  /** Where a new service's card goes while its sheet is open. */
  const [newService, setNewService] = useState<{ x: number; y: number } | null>(null);
  /** Where a new MCP server's card goes while its sheet is open (only its admins register one). */
  const [newMcp, setNewMcp] = useState<{ x: number; y: number } | null>(null);
  /** Where a repository's card goes while its sheet is open. */
  const [newRepo, setNewRepo] = useState<{ x: number; y: number } | null>(null);
  const live = useProjectServices(project.id, ws.kinds.has("service"));
  const staged = ws.staged[project.id] ?? [];
  const busy = staged.some((s) => s.phase === "creating");
  // Services whose environments changed since their live deployment: staged too (Railway's).
  const changed = stagedChanges(ws, project);
  const [reviewing, setReviewing] = useState(false);
  const pending = staged.length + changed.length;
  const repos = useMemo(() => new Set(project.resources.filter((r) => r.kind === "repo").map((r) => r.ref)), [project.resources]);
  const agents = useAgents();
  const working = agents ? threadsOf(agents, repos).filter((t) => t.status !== "idle").length : 0;
  // Open while the project has a repository its agents can work in; the toggle decides after that.
  const [agentsOpen, setAgentsOpen] = useState(repos.size > 0);
  // On a phone the panel covers the page instead of sitting beside it: closed until asked for.
  useEffect(() => {
    if (!window.matchMedia("(min-width: 768px)").matches) setAgentsOpen(false);
  }, []);
  const [overlay, setOverlay] = useState(false);
  const canvas = tab === "canvas";

  useEffect(() => setSelected(null), [project.id]);

  const cards: Card[] = useMemo(
    () => [
      ...project.resources.map((r): Card => {
        const key = resourceKey(r);
        return { type: "placed", key, x: r.x, y: r.y, view: ws.inventory.get(key) ?? missing(r) };
      }),
      ...staged.map((s): Card => ({ type: "staged", key: s.id, x: s.x, y: s.y, staged: s })),
    ],
    [project.resources, staged, ws.inventory, ws.status],
  );
  // A service and the databases it links, joined on the canvas (Railway's lines).
  const edges = useMemo(() => {
    const placed = new Set(cards.map((c) => c.key));
    return (live.services ?? []).flatMap((s) =>
      (s.links ?? []).map((l) => [`service:${s.id}`, `${l.kind}:${l.ref}`] as [string, string]).filter(([a, b]) => placed.has(a) && placed.has(b)),
    );
  }, [live.services, cards]);
  const current = cards.find((c) => c.key === selected) ?? null;
  // Once the canvas is known, so the card's spot is a free one.
  const ready = ws.status === "ready";
  useEffect(() => {
    if (askedAdd === "repo" && ready) setNewRepo(freeSpot(cards));
    // eslint-disable-next-line react-hooks/exhaustive-deps -- asked once, not again as cards move
  }, [askedAdd, ready]);

  const fail = (e: unknown) => setError(e instanceof Error ? e.message : String(e));
  const stage = (kind: ResourceKind) => {
    if (kind === "service") {
      // A service needs a source before it can be anything: its own sheet, made at once.
      setAdding(false);
      setSelected(null);
      setNewMcp(null);
      setNewRepo(null);
      setNewService(freeSpot([...cards, ...staged]));
      return;
    }
    const taken = new Set([...ws.inventory.values()].map((v) => v.name).concat(staged.map((s) => s.name)));
    const s = workspace.stage(project.id, kind, suggestName(kind, project.name, taken));
    setAdding(false);
    setSelected(s.id);
  };
  const addMcp = manages(project.role)
    ? () => {
        setAdding(false);
        setSelected(null);
        setNewService(null);
        setNewRepo(null);
        setNewMcp(freeSpot(cards));
      }
    : undefined;
  const addRepo = () => {
    setAdding(false);
    setSelected(null);
    setNewService(null);
    setNewMcp(null);
    setNewRepo(freeSpot(cards));
  };
  const attach = (v: ResourceView) => {
    const spot = freeSpot(cards);
    setAdding(false);
    workspace.place(project.id, v.kind, v.ref, spot.x, spot.y).then(() => setSelected(resourceKey(v)), fail);
  };
  const deploy = () => {
    setSelected(null);
    // Redeploys are read before they're fired: what changed in each, in one sheet.
    if (changed.length) setReviewing(true);
    else void workspace.deploy(project.id);
  };


  return (
    <AppShell
      bleed
      crumb={
        <button onClick={() => setSettings(true)} className="flex min-w-0 items-center gap-2 rounded-md py-0.5 pr-1.5 pl-0.5 transition-colors hover:bg-fg/[0.05]" title="Project settings">
          <ProjectIcon project={project} className="size-5" />
          <span title={project.name} className="truncate">{project.name}</span>
          {project.description && <span title={project.description} className="truncate font-normal text-subtle max-lg:hidden">{project.description}</span>}
        </button>
      }
      actions={
        <>
          {pending > 0 && (
            <span className="flex items-center gap-2 border-r border-line pr-2 text-[12px] text-muted">
              <span className="rounded border border-accent/40 px-1.5 font-mono text-[10.5px] text-accent">{pending}</span>
              <span className="max-md:hidden">{pending === 1 ? "staged change" : "staged changes"}</span>
              {staged.length > 0 && (
                <button disabled={busy} onClick={() => workspace.unstage(project.id)} className="rounded px-1.5 py-1 hover:bg-fg/[0.05] hover:text-fg disabled:opacity-50">
                  Discard
                </button>
              )}
              <button
                disabled={busy}
                onClick={deploy}
                className="h-7 rounded-md bg-fg px-2.5 text-[12px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-50"
              >
                {busy ? "Deploying…" : changed.length ? "Review and deploy" : "Deploy"}
              </button>
            </span>
          )}
          <ProjectTabs project={project.id} current={tab} />
          {canvas && (
            <button
              className={`grid size-7 place-items-center rounded-md transition-colors ${overlay ? "bg-fg/[0.07] text-fg" : "text-muted hover:bg-fg/[0.05] hover:text-fg"}`}
              onClick={() => setOverlay((o) => !o)}
              aria-pressed={overlay}
              aria-label="Show previews on the canvas"
              title="Show each preview's branches beside their parents"
            >
              <Eye className="size-4" />
            </button>
          )}
          <ProjectDrift project={project} />
          <button className={`${btn} ${agentsOpen ? "border-line-3 bg-fg/[0.06]" : ""}`} onClick={() => setAgentsOpen((o) => !o)} aria-pressed={agentsOpen} title="This project's agents">
            <Bot className="size-3.5" />
            <span className="max-md:hidden">Agents</span>
            {working > 0 && <span className="pulse-dot size-1.5 rounded-full bg-accent" aria-label={`${working} working`} />}
          </button>
          {canvas && (
            <button ref={addButton} className={btn} onClick={() => setAdding((a) => !a)} aria-expanded={adding}>
              <Plus className="size-3.5" />
              Add
            </button>
          )}
          <button onClick={() => setSettings(true)} aria-label="Project settings" title="Project settings" className="grid size-7 place-items-center rounded-md text-muted hover:bg-fg/[0.05] hover:text-fg">
            <Settings className="size-4" />
          </button>
        </>
      }
    >
      <div className="absolute inset-0 overflow-clip">
        {!canvas && (
          <div className={`absolute inset-y-0 right-0 left-0 transition-[left] duration-300 ease-drawer motion-reduce:transition-none ${agentsOpen ? "md:left-[272px]" : ""}`}>
            {children}
          </div>
        )}
        {canvas && <Board
          shift={agentsOpen ? 272 : 0}
          cards={cards}
          edges={edges}
          selected={selected}
          onSelect={(k) => {
            setSelected(k);
            if (k) {
              setNewService(null);
              setNewMcp(null);
              setNewRepo(null);
            }
            setAdding(false);
          }}
          onMove={(c, x, y) => {
            if (c.type === "staged") workspace.updateStaged(project.id, c.key, { x, y });
            else workspace.place(project.id, c.view.kind, c.view.ref, x, y).catch(fail);
          }}
        >
          {overlay && <PreviewsOverlay projectId={project.id} placed={project.resources} />}
        </Board>}
        {canvas && cards.length === 0 && ws.status === "ready" && (
          <Empty
            ws={ws}
            project={project}
            onNew={stage}
            onAttach={attach}
            onRepo={addRepo}
            onMcp={addMcp}
            drop={
              ws.kinds.has("service") ? (
                <FolderDeploy
                  compact
                  env="production"
                  make={(name) => appsApi.create({ project: project.id, name, source: { kind: "upload" }, x: 48, y: 48 })}
                  onDeployed={(_, s) => {
                    if (!s) return;
                    workspace.added(project.id, serviceView(s), 48, 48);
                    live.refresh();
                    void navigate({ to: "/dashboard/apps/$id", params: { id: s.id } });
                  }}
                />
              ) : null
            }
          />
        )}
        <ProjectAgents open={agentsOpen} repos={repos} onClose={() => setAgentsOpen(false)} />
        <AddMenu open={canvas && adding} ws={ws} project={project} onClose={() => {
            setAdding(false);
            addButton.current?.focus();
          }} onNew={stage} onAttach={attach} onRepo={addRepo} onMcp={addMcp} />
        {error && (
          <button
            onClick={() => setError(null)}
            className="rise absolute bottom-3 left-1/2 z-30 -translate-x-1/2 rounded-lg border border-danger/40 bg-sheet px-3 py-1.5 text-[12px] text-danger shadow-pop"
          >
            {error}
          </button>
        )}
        <Inspector
          open={canvas && (!!current || !!newService || !!newMcp || !!newRepo)}
          onClose={() => {
            setSelected(null);
            setNewService(null);
            setNewMcp(null);
            setNewRepo(null);
          }}
        >
          {newRepo && !current ? (
            <NewRepoSheet
              project={project}
              spot={newRepo}
              onClose={() => setNewRepo(null)}
              onAdded={(r) => {
                // Its card, selected: the clone line and where it opens are the next thing wanted.
                setNewRepo(null);
                setSelected(resourceKey({ kind: "repo", ref: r.full_name }));
              }}
            />
          ) : newMcp && !current ? (
            <NewMcpServerSheet
              key={`mcp:${newMcp.x}:${newMcp.y}`}
              project={project}
              onClose={() => setNewMcp(null)}
              onMade={async (u) => {
                // rolld put its card on the canvas; move it to the free spot, then on to its review:
                // nothing is offered to agents before one.
                workspace.added(project.id, mcpUpstream(u), newMcp.x, newMcp.y);
                setNewMcp(null);
                await workspace.place(project.id, "mcp_upstream", u.id, newMcp.x, newMcp.y).catch(fail);
                void navigate({ href: mcpUpstream(u).href });
              }}
            />
          ) : newService && !current ? (
            <NewServiceSheet
              project={project}
              spot={newService}
              onClose={() => setNewService(null)}
              onImported={() => {
                setNewService(null);
                live.refresh();
              }}
              onCreated={(s) => {
                workspace.added(project.id, serviceView(s), newService.x, newService.y);
                setNewService(null);
                live.refresh();
                // Its first build, as it happens: the service page's Deployments tab streams it,
                // then says it's live (or why it isn't).
                void navigate({ to: "/dashboard/apps/$id", params: { id: s.id } });
              }}
            />
          ) : current?.type === "placed" ? (
            <ResourceSheet
              key={current.key}
              view={current.view}
              spent={ws.spend.get(current.key)}
              onClose={() => setSelected(null)}
              onRemove={() => {
                setSelected(null);
                workspace.unplace(project.id, current.view.kind, current.view.ref).catch(fail);
              }}
            />
          ) : current?.type === "staged" ? (
            <StagedSheet
              key={current.key}
              staged={current.staged}
              onClose={() => setSelected(null)}
              onRename={(name) => workspace.updateStaged(project.id, current.key, { name })}
              onRemove={() => {
                setSelected(null);
                workspace.unstage(project.id, current.key);
              }}
              onDeploy={deploy}
            />
          ) : null}
        </Inspector>
      </div>
      <DeployChanges ws={ws} project={project} open={reviewing} onClose={() => setReviewing(false)} />
      <ProjectSettings project={project} open={settings} initialTab={asked === "services" ? "apps" : "general"} onClose={() => setSettings(false)} />
    </AppShell>
  );
}

/** The project's frame while the workspace loads: its name's place in the header and the dot grid, so the
 *  page doesn't move when it arrives. */
function ProjectLoading() {
  useMarkBusy(true);
  return (
    <AppShell
      bleed
      crumb={<SkeletonCrumb />}
    >
      <div aria-busy="true" className="absolute inset-0 bg-[radial-gradient(var(--line-3)_1px,transparent_1.3px)] [background-size:20px_20px]">
        <span className="sr-only" role="status">
          Loading the project
        </span>
      </div>
    </AppShell>
  );
}

/**
 * An empty project: what it could run, as one list (Railway's "What can we help with?"): deploy your
 * code, a database or storage, its secrets and variables, or something already made. Then a folder
 * dropped anywhere on that list's foot deploys it.
 */
function Empty({
  ws,
  project,
  onNew,
  onAttach,
  onRepo,
  onMcp,
  drop,
}: {
  ws: WorkspaceState;
  project: WorkspaceProject;
  onNew: (k: ResourceKind) => void;
  onAttach: (v: ResourceView) => void;
  onRepo: () => void;
  onMcp?: () => void;
  drop?: ReactNode;
}) {
  return (
    <div className="pointer-events-none absolute inset-0 overflow-y-auto p-4">
      <div className="rise pointer-events-auto mx-auto flex min-h-full w-full max-w-[440px] flex-col justify-center py-6">
        <h2 className="text-center text-[18px] font-semibold tracking-[-0.045em]">What should {project.name} run?</h2>
        <p className="mt-1 text-center text-[12.5px] text-muted">Everything in a project scales to zero when it&apos;s idle.</p>
        <div className="mt-5 overflow-hidden rounded-xl border border-line-2 bg-sheet shadow-card inset-shadow-highlight">
          <AddList ws={ws} project={project} inline onNew={onNew} onAttach={onAttach} onRepo={onRepo} onMcp={onMcp} />
        </div>
        {drop && <div className="mt-3">{drop}</div>}
      </div>
    </div>
  );
}

/** "Add": the same list as a menu from the header's button. */
function AddMenu({
  open,
  ws,
  project,
  onClose,
  onNew,
  onAttach,
  onRepo,
  onMcp,
}: {
  open: boolean;
  ws: WorkspaceState;
  project: WorkspaceProject;
  onClose: () => void;
  onNew: (k: ResourceKind) => void;
  onAttach: (v: ResourceView) => void;
  onRepo: () => void;
  onMcp?: () => void;
}) {
  return (
    // Closed, it stays mounted to fade out, but out of the Tab order and the screen reader's view.
    <div
      aria-hidden={!open}
      inert={!open}
      className={`absolute top-2 right-2 z-30 w-[310px] origin-top-right overflow-hidden rounded-xl border border-line-2 bg-popover shadow-pop inset-shadow-highlight transition-[opacity,transform] duration-150 ease-out-soft motion-reduce:transition-none ${
        open ? "scale-100 opacity-100" : "pointer-events-none scale-95 opacity-0"
      }`}
      onKeyDown={(e) => e.key === "Escape" && onClose()}
    >
      <AddList ws={ws} project={project} open={open} onNew={onNew} onAttach={onAttach} onRepo={onRepo} onMcp={onMcp} />
    </div>
  );
}
