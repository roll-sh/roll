import { KeyRound, Plus } from "lucide-react";
import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import { showAgents } from "@/lib/agents-surface";
import { attention, nextSteps, summary, tally } from "@/lib/home-overview";
import { allFindings, deletedProjects, recoverEnvironment, recoverProject, type DeletedProject, type ProjectFindings } from "@/lib/secrets-api";
import { resourceKey } from "@/lib/workspace-resources";
import { loadWorkspace, useWorkspace, type WorkspaceState } from "@/lib/workspace-store";
import { AppShell } from "../app-shell";
import { Loaded, LoadFailed, Skeleton, SkeletonCards } from "../loading";
import { AgentRow, threadsOf, useAgentsState } from "./agents";
import { FleetPanel, LoosePanel, MonthPanel, NewProjectCard, NextSteps, Panel, ProjectCard } from "./home-panels";
import { HomePrompt } from "./home-prompt";
import { openNewProject } from "./new-project";

/**
 * `/dashboard`: the workspace at a glance. On the left what you act on (a goal for the agents, the
 * projects with their canvases small, what's left to set up, the agents at work); on the right
 * what you read (the month's spend and where it goes, every resource by product, what's in no
 * project yet). Everything is from the workspace store and the agents' mirror: figures that
 * didn't load are a dash, never "$0.00".
 */
export function Home() {
  const ws = useWorkspace();
  const { data: agents, problem } = useAgentsState();
  const placed = new Set(ws.projects.flatMap((p) => p.resources.map(resourceKey)));
  const loose = [...ws.inventory.values()].filter((v) => !placed.has(resourceKey(v)));
  const ready = ws.status !== "loading";
  const known = ws.status === "ready";
  const wants = known ? attention(ws.projects, ws.inventory) : [];
  const threads = agents ? threadsOf(agents) : [];
  const waiting = threads.filter((t) => t.status === "waiting").length;
  const steps = nextSteps(ws.projects, ws.inventory, agents ? agents.machines.size > 0 || agents.threads.size > 0 : null);
  // An empty project is where the next thing goes.
  const emptiest = ws.projects.find((p) => !p.resources.length) ?? ws.projects[0];

  return (
    <AppShell crumb="Home" wide>
      <header className="flex flex-wrap items-end gap-x-4 gap-y-3">
        <div className="min-w-0">
          <h1 className="text-[20px] font-semibold tracking-[-0.045em]">Home</h1>
          <div className="mt-0.5 flex h-[19px] items-center text-[12.5px] text-muted">
            {known ? summary(ws.projects, tally(ws.inventory.values())) : ready ? "Projects didn't load" : <Skeleton className="h-2.5 w-56" />}
          </div>
        </div>
        <button
          onClick={openNewProject}
          className="ml-auto flex h-7 shrink-0 items-center gap-1.5 rounded-lg border border-line-2 bg-raised px-2.5 text-[12px] text-fg inset-shadow-highlight transition-colors duration-150 hover:border-line-3"
        >
          <Plus className="size-3.5" />
          New project
        </button>
      </header>

      {(wants.length > 0 || waiting > 0) && (
        <ul className="arrive mt-3 flex flex-wrap gap-1.5">
          {waiting > 0 && (
            <li>
              <button onClick={() => showAgents({ kind: "canvas" })} className={`${PILL} border-accent/35 text-accent`}>
                <i aria-hidden className="size-1.5 rounded-full shadow-[inset_0_0_0_1.5px_var(--accent)]" />
                {waiting} {waiting === 1 ? "agent is" : "agents are"} waiting for you
              </button>
            </li>
          )}
          {wants.map((w) => (
            <li key={w.key}>
              <Link href={w.href} className={`${PILL} ${w.tone === "danger" ? "border-danger/35 text-danger" : "border-accent/35 text-accent"}`}>
                <i aria-hidden className={`size-1.5 rounded-full ${w.tone === "danger" ? "bg-danger" : "bg-accent"}`} />
                {w.text}
              </Link>
            </li>
          ))}
        </ul>
      )}

      <div className="mt-5 grid items-start gap-3 lg:grid-cols-12">
        <div className="flex min-w-0 flex-col gap-3 lg:col-span-8">
          <HomePrompt agents={agents} problem={problem} ideas={ideas(ws)} />

          <section>
            <div className="flex h-9 items-center gap-2 px-0.5">
              <h2 className="text-[12.5px] font-semibold tracking-[-0.015em]">Projects</h2>
              {known && <span className="font-mono text-[10.5px] text-subtle">{ws.projects.length}</span>}
            </div>
            {ws.status === "error" ? (
              <LoadFailed what="Projects" error={ws.error ?? "unknown error"} onRetry={() => void loadWorkspace()} />
            ) : (
              <Loaded ready={ready} skeleton={<SkeletonCards count={2} className="lg:grid-cols-2" />}>
                <div className="grid gap-3 sm:grid-cols-2">
                  {ws.projects.map((p) => (
                    <ProjectCard key={p.id} project={p} ws={ws} />
                  ))}
                  {/* The row's free place (the header's button makes one too): never a card alone on a row. */}
                  {ws.projects.length % 2 === (ws.projects.length ? 1 : 0) && <NewProjectCard first={!ws.projects.length} />}
                </div>
              </Loaded>
            )}
          </section>

          {threads.length > 0 && (
            <Panel title="Agents" aside={threads.length}>
              <div className="grid gap-px border-t border-line p-1.5 sm:grid-cols-2">
                {threads.slice(0, 6).map((t) => (
                  <AgentRow key={t.id} thread={t} />
                ))}
              </div>
            </Panel>
          )}

          {known && steps.some((s) => !s.done) && (
            <NextSteps
              steps={steps}
              act={{
                project: { label: "New project", run: openNewProject },
                resource: emptiest ? { label: `Open ${emptiest.name}`, href: `/dashboard/projects/${emptiest.id}` } : { label: "New project", run: openNewProject },
                repo: { label: "Open Code", href: "/dashboard/code" },
                agent: { label: "Open agents", run: () => showAgents({ kind: "canvas" }) },
              }}
            />
          )}
        </div>

        <div className="flex min-w-0 flex-col gap-3 lg:col-span-4">
          <MonthPanel ws={ws} known={known} ready={ready} />
          {known && <FleetPanel ws={ws} />}
          {known && loose.length > 0 && <LoosePanel loose={loose} />}
        </div>
      </div>

      {/* Found after the page shows (nothing when none), so below everything that's already there. */}
      <SecretsToFix />
      <RecentlyDeleted />
    </AppShell>
  );
}

const PILL = "flex h-6 items-center gap-1.5 rounded-full border px-2.5 text-[11.5px] transition-colors duration-150 hover:bg-fg/[0.04]";

/** Goals that fit what the workspace holds: about what's failing first, then its repositories, then anything. */
function ideas(ws: WorkspaceState): string[] {
  const views = [...ws.inventory.values()];
  const failed = views.find((v) => v.state === "failed");
  const repo = views.find((v) => v.kind === "repo");
  return [
    ...(failed ? [`Find out why ${failed.name} is failing and fix it`] : []),
    repo ? `Review the open changes in ${repo.name}` : "Review my open changes",
    "Fix the failing checks",
    "Write tests for what changed today",
  ].slice(0, 3);
}

const SERIOUS = new Set(["decoy_used", "expired", "missing", "exposed", "public"]);

/** Secrets that need fixing now (expired, missing, exposed), in every project: nothing when none. */
function SecretsToFix() {
  const [projects, setProjects] = useState<ProjectFindings[]>([]);
  useEffect(() => {
    let live = true;
    allFindings().then(
      (all) => live && setProjects(all.map((p) => ({ ...p, findings: p.findings.filter((f) => SERIOUS.has(f.issue)) })).filter((p) => p.findings.length)),
      () => live && setProjects([]),
    );
    return () => {
      live = false;
    };
  }, []);
  if (!projects.length) return null;
  return (
    <section className="arrive mt-10">
      <h2 className="text-[15px] font-semibold tracking-[-0.03em]">Secrets to fix</h2>
      <div className="mt-3 divide-y divide-line rounded-xl border border-line-2 bg-panel">
        {projects.map((p) =>
          p.findings.slice(0, 5).map((f) => (
            <Link
              key={`${p.project}/${f.environment}/${f.path}/${f.key}/${f.issue}`}
              href={`/dashboard/projects/${p.project}/secrets?view=health`}
              className="flex items-center gap-3 px-3 py-2 text-[12.5px] transition-colors hover:bg-fg/[0.03]"
            >
              <KeyRound className="size-3.5 text-muted" />
              <span className="text-fg">{p.project_name}</span>
              <span className="font-mono text-muted">{f.key}</span>
              <span className="text-subtle">{f.environment}</span>
              <span className="ml-auto text-[11.5px] text-danger">
                {f.detail.startsWith(f.issue) ? f.detail : `${f.issue}: ${f.detail}`}
              </span>
            </Link>
          )),
        )}
      </div>
    </section>
  );
}

/** One row of "Recently deleted": a project, or an environment of one. */
const deletedKey = (d: DeletedProject) => (d.environment ? `${d.project}/${d.environment}` : d.project);

/** Deleted projects and environments whose secrets are still recoverable (roll secrets' window): nothing when none. */
function RecentlyDeleted() {
  const [deleted, setDeleted] = useState<DeletedProject[]>([]);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    deletedProjects().then(
      (all) => live && setDeleted(all),
      () => live && setDeleted([]),
    );
    return () => {
      live = false;
    };
  }, []);
  if (!deleted.length) return null;
  const recover = async (p: DeletedProject) => {
    setBusy(deletedKey(p));
    setError(null);
    try {
      if (p.environment) await recoverEnvironment(p.project, p.environment);
      else await recoverProject(p.project);
      setDeleted((all) => all.filter((d) => deletedKey(d) !== deletedKey(p)));
      if (!p.environment) await loadWorkspace();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };
  return (
    <section className="arrive mt-10">
      <h2 className="text-[15px] font-semibold tracking-[-0.03em]">Recently deleted</h2>
      <p className="mt-0.5 text-[12.5px] text-muted">Their secrets are kept until the date shown; restoring a project brings its canvas back, and restoring an environment makes its secrets and references work again.</p>
      {error && <p className="mt-2 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[12px] text-danger">{error}</p>}
      <div className="mt-3 divide-y divide-line rounded-xl border border-line-2 bg-panel">
        {deleted.map((p) => (
          <div key={deletedKey(p)} className="flex items-center gap-3 px-3 py-2 text-[12.5px]">
            <span className="text-fg">
              {p.name}
              {p.environment && <span className="text-muted"> · {p.environment}</span>}
            </span>
            <span className="font-mono text-[11px] text-subtle">{p.environment ? "environment" : p.project}</span>
            <span className="ml-auto text-[11.5px] text-muted">until {new Date(p.purge_at).toLocaleDateString()}</span>
            <button
              disabled={busy !== null}
              onClick={() => void recover(p)}
              className="h-7 rounded-lg border border-line-2 px-2.5 text-[12px] text-fg transition-colors hover:bg-fg/[0.04] disabled:opacity-40"
            >
              {busy === deletedKey(p) ? "Restoring…" : "Restore"}
            </button>
          </div>
        ))}
      </div>
    </section>
  );
}
