import { KeyRound } from "lucide-react";
import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import { showAgents } from "@/lib/agents-surface";
import { attention, nextSteps } from "@/lib/home-overview";
import { invitePills, NOTHING, pills, reviewPills, useInviteAsks, useNeedsYou, useReviewAsks } from "@/lib/home-waiting";
import type { DeletedProject, ProjectFindings } from "@roll/secrets/types";
import { allFindings, deletedProjects, recoverEnvironment, recoverProject } from "@/lib/secrets-home";
import { toFix } from "@/lib/secrets-health";
import type { ResourceView } from "@/lib/workspace-resources";
import { loadWorkspace, useWorkspace } from "@/lib/workspace-store";
import { inContext, projectInScope, useOrgs } from "@/lib/org-scope";
import { useContextBilling } from "@/lib/billing-summary";
import { AppShell } from "../app-shell";
import { Loaded, LoadFailed } from "../loading";
import { AgentRow, threadsOf, useAgentsState } from "./agents";
import { HomeActions, HomeCrumb } from "./home-bar";
import { FleetPanel, LoosePanel, MonthPanel, NewProjectCard, NextSteps, Panel, PROJECT_GRID, ProjectCard, ProjectCardsSkeleton } from "./home-panels";
import { HomePrompt } from "./home-prompt";
import { openNewProject } from "./new-project-open";
import { ISSUE_TITLE } from "@/lib/secrets-issues";
import { useProjectList } from "@/lib/project-list";
import { takeReturn } from "@/lib/return-to";

/**
 * `/dashboard`: what wants the viewer, a prompt to hand something to a bot or the agents, then
 * their projects in the sidebar's order (every one they reach in their own view, an org's in the
 * org's). What there's to read (agents at work, the month's spend, resources by product, what's in
 * no project) comes under them, each only when there's something in it: never a row of zeros. The
 * page lays itself out by its own width, which a bot's panel beside it narrows.
 */
export function Home() {
  // Signed in through GitHub, Google or SSO from an OAuth client's or a device's page, whose long
  // address the provider's return couldn't carry: back to it.
  useEffect(() => {
    const to = takeReturn();
    if (to) window.location.replace(to);
  }, []);
  const ws = useWorkspace();
  const orgs = useOrgs();
  const personal = orgs.scope === "personal";
  // The switcher's context (lib/org-scope.ts): an org's Home reads the org's alone. What a person
  // pays for is still their own projects', not their orgs'.
  const context = inContext(ws.projects, ws.inventory, orgs.scope);
  const listed = useProjectList().projects.filter((r) => personal || projectInScope(r.project, orgs.scope));
  const projects = listed.map((r) => r.project);
  const inventory = personal ? ws.inventory : context.inventory;
  const billing = useContextBilling();
  const { data: agents, problem } = useAgentsState();
  const known = ws.status === "ready";
  const needs = useNeedsYou();
  const reviews = useReviewAsks();
  const invites = useInviteAsks();
  const waitingOn = known ? projects.flatMap((p) => pills(p, needs.get(p.id) ?? NOTHING)).concat(reviewPills(reviews), invitePills(invites)) : [];
  // What's failing or wants you first (alerts too), then what waits: a stable sort keeps each project's order.
  const wants = known ? [...attention(projects, inventory), ...waitingOn].sort((a, b) => (a.tone === "danger" ? 0 : 1) - (b.tone === "danger" ? 0 : 1)) : [];
  const threads = agents ? threadsOf(agents) : [];
  const waiting = threads.filter((t) => t.status === "waiting").length;
  const steps = nextSteps(projects, inventory, agents ? agents.machines.size > 0 || agents.threads.size > 0 : null);
  // An empty project is where the next thing goes.
  const emptiest = projects.find((p) => !p.resources.length) ?? projects[0];

  return (
    <AppShell wide crumb={<HomeCrumb />} actions={<HomeActions connected={steps.some((s) => s.key === "agent" && s.done)} />}>
      <h1 className="sr-only">Home</h1>
      <div className="@container flex flex-col gap-6">
        <div>
          {(wants.length > 0 || waiting > 0) && (
            <ul className="arrive mb-3 flex flex-wrap gap-1.5">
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
          <HomePrompt agents={agents} problem={problem} ideas={ideas(inventory)} />
        </div>

        <section aria-label="Projects">
          <h2 className="mb-2.5 px-0.5 text-[13px] font-semibold tracking-[-0.015em]">Projects</h2>
          {ws.status === "error" ? (
            <LoadFailed what="Projects" error={ws.error ?? "unknown error"} onRetry={() => void loadWorkspace()} />
          ) : (
            <Loaded ready={ws.status !== "loading"} skeleton={<ProjectCardsSkeleton />}>
              <div className={PROJECT_GRID}>
                {listed.map((r) => (
                  <ProjectCard key={r.project.id} {...r} waits={needs.get(r.project.id) ?? NOTHING} ws={ws} />
                ))}
                <NewProjectCard first={!ws.projects.length} />
              </div>
            </Loaded>
          )}
        </section>

        {known && steps.some((s) => !s.done) && (
          <NextSteps
            steps={steps}
            act={{
              project: { label: "New project", run: openNewProject },
              resource: emptiest ? { label: `Open ${emptiest.name}`, href: `/dashboard/projects/${emptiest.id}` } : { label: "New project", run: openNewProject },
              repo: emptiest ? { label: `Add one to ${emptiest.name}`, href: `/dashboard/projects/${emptiest.id}?add=repo` } : { label: "New project", run: openNewProject },
              agent: { label: "Open agents", run: () => showAgents({ kind: "canvas" }) },
            }}
          />
        )}

        <div className="grid items-start gap-2.5 empty:hidden @3xl:grid-cols-2">
          {threads.length > 0 && (
            <Panel title="Agents" aside={threads.length}>
              <div className="border-t border-line p-1.5">
                {threads.slice(0, 6).map((t) => (
                  <AgentRow key={t.id} thread={t} />
                ))}
              </div>
            </Panel>
          )}
          <MonthPanel ws={ws} projects={context.projects} billing={billing} known={known} />
          {known && inventory.size > 0 && <FleetPanel ws={ws} inventory={inventory} branches={context.branches} />}
          {known && context.loose.length > 0 && <LoosePanel loose={context.loose} />}
        </div>
      </div>

      {/* Found after the page shows (nothing when none), so below everything that's already there. */}
      <SecretsToFix shows={(project) => personal || context.shows(project)} />
      <RecentlyDeleted shows={context.shows} />
    </AppShell>
  );
}

const PILL = "flex h-6 items-center gap-1.5 rounded-full border px-2.5 text-[11.5px] transition-colors duration-150 hover:bg-fg/[0.04]";

/** Goals that fit what the workspace holds: about what's failing first, then its repositories, then anything. */
function ideas(inventory: Map<string, ResourceView>): string[] {
  const views = [...inventory.values()];
  const failed = views.find((v) => v.state === "failed");
  const repo = views.find((v) => v.kind === "repo");
  // Without a repository there are no pull requests, checks or changes to ask about (a new
  // install offered them): what an agent can do there is make things.
  const work = repo
    ? [`Review the open pull requests in ${repo.name}`, "Fix the failing checks", "Write tests for what changed today"]
    : ["Set up a project for my app: a service, a database and a cache", "Start a repository for a new app", "Explain what roll can run and what it costs"];
  return [...(failed ? [`Find out why ${failed.name} is failing and fix it`] : []), ...work].slice(0, 3);
}

/** Secrets that need fixing now (open critical and serious findings: leaked, expired, missing, exposed…), in the context's projects: nothing when none. */
function SecretsToFix({ shows }: { shows: (project: string) => boolean }) {
  const [projects, setProjects] = useState<ProjectFindings[]>([]);
  useEffect(() => {
    let live = true;
    allFindings().then(
      (all) => live && setProjects(all.map((p) => ({ ...p, findings: toFix(p.findings) })).filter((p) => p.findings.length)),
      () => live && setProjects([]),
    );
    return () => {
      live = false;
    };
  }, []);
  const mine = projects.filter((p) => shows(p.project));
  if (!mine.length) return null;
  return (
    <section className="arrive mt-10">
      <h2 className="text-[15px] font-semibold tracking-[-0.03em]">Secrets to fix</h2>
      <div className="mt-3 divide-y divide-line rounded-xl border border-line-2 bg-panel">
        {mine.map((p) =>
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
              {/* What it is, as Health calls it, then roll's detail: never the issue's id. */}
              <span className="ml-auto flex min-w-0 items-baseline gap-2 text-[11.5px]">
                <span className="shrink-0 text-danger">{ISSUE_TITLE[f.issue] ?? f.issue}</span>
                {f.detail && <span title={f.detail} className="min-w-0 truncate text-muted">{f.detail}</span>}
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

/**
 * Deleted projects and environments whose secrets are still recoverable (roll secrets' window), in
 * the context: an environment by its project's; a whole project (its owner went with it) in the
 * person's own. Nothing when none.
 */
function RecentlyDeleted({ shows }: { shows: (project: string) => boolean }) {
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
  const mine = deleted.filter((d) => shows(d.project));
  if (!mine.length) return null;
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
        {mine.map((p) => (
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
