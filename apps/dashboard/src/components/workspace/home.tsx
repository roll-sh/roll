import { KeyRound } from "lucide-react";
import { Suspense, useEffect, useState } from "react";
import { Link } from "@/components/link";
import { showAgents } from "@/lib/agents-surface";
import { attention, nextSteps } from "@/lib/home-overview";
import { invitePills, NOTHING, pills, reviewPills, useInviteAsks, useNeedsYou, useReviewAsks } from "@/lib/home-waiting";
import type { DeletedProject, ProjectFindings } from "@roll/secrets/types";
import { allFindings, deletedProjects, recoverEnvironment, recoverProject } from "@/lib/secrets-home";
import { toFix } from "@/lib/secrets-health";
import { loadWorkspace, useWorkspace } from "@/lib/workspace-store";
import { inContext, projectInScope, useOrgs } from "@/lib/org-scope";
import { useContextBilling } from "@/lib/billing-summary";
import { AppShell } from "../app-shell";
import { onDemand } from "../on-demand";
import { LoadFailed } from "../loading";
import { threadsOf, useAgentsState } from "./agents";
import { HomeActions, HomeCrumb } from "./home-bar";
import { FleetPanel, LoosePanel, MonthPanel, NextSteps, NumbersSkeleton } from "./home-panels";
import { openNewProject } from "./new-project-open";
import { ISSUE_TITLE } from "@/lib/secrets-issues";
import { useBotDays, useNumbers, useSpend } from "@/lib/home-numbers";
import { useRoster } from "@/lib/bots-roster";
import { useProjectList } from "@/lib/project-list";
import { useViewer } from "@/lib/viewer";
import { takeReturn } from "@/lib/return-to";

// They show only once their data is here, so their code isn't in the page's first load.
const NumbersPanel = onDemand(() => import("./home-numbers").then((m) => m.NumbersPanel));
const ModelsPanel = onDemand(() => import("./home-numbers").then((m) => m.ModelsPanel));
const ProjectsPanel = onDemand(() => import("./home-numbers").then((m) => m.ProjectsPanel));
const BotsPanel = onDemand(() => import("./home-numbers").then((m) => m.BotsPanel));

/**
 * `/dashboard`: what wants the viewer, then how things are going: what was spent and what the agents
 * did a day at a time, beside the month's plan and the models, then each bot's days, what each project runs and
 * costs, and the resources by product. In the person's own view it's everything they reach, in an
 * org's the org's. It's to read: bots, projects and agents are opened in the sidebar. A panel with
 * nothing in it isn't there. The page lays itself out by its own width, which a bot's panel beside
 * it narrows.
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
  const { data: agents } = useAgentsState();
  const viewer = useViewer();
  const me = viewer.status === "signed_in" ? viewer.handle : null;
  const org = personal ? null : (orgs.orgs.find((o) => o.id === orgs.scope)?.name ?? null);
  // Everyone whose agents and spend count here: the org, or the viewer and every org they're in.
  const owners = personal ? (orgs.status === "loading" ? [] : [...(me ? [me] : []), ...orgs.orgs.map((o) => o.name)]) : org ? [org] : [];
  const numbers = useNumbers(owners, me);
  const spend = useSpend(owners, me, billing.status === "loading" ? undefined : billing.status !== "none" || billing.why !== "off");
  const roster = useRoster().bots;
  const bots = useBotDays(personal ? roster : roster.filter((r) => r.bot.owner === org));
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
      <div className="@container flex flex-col gap-2.5">
        {(wants.length > 0 || waiting > 0) && (
          <ul className="arrive mb-1 flex flex-wrap gap-1.5">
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

        <div className="flex flex-col gap-2.5 @4xl:flex-row">
          <div className="min-w-0 flex-1 empty:hidden">
            {/* An open daemon has nobody whose numbers these would be. */}
            {(me || org || viewer.status === "checking") && (
              <Suspense fallback={<NumbersSkeleton />}>
                <NumbersPanel numbers={numbers} spend={spend} />
              </Suspense>
            )}
          </div>
          {/* As tall as the chart: the last panel takes what's left. */}
          <div className="flex shrink-0 flex-col gap-2.5 empty:hidden @4xl:w-[320px] @4xl:*:last:flex-1">
            <MonthPanel ws={ws} projects={context.projects} billing={billing} known={known} />
            {numbers && (
              <Suspense>
                <ModelsPanel models={numbers.models} />
              </Suspense>
            )}
          </div>
        </div>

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

        {ws.status === "error" && <LoadFailed what="Projects" error={ws.error ?? "unknown error"} onRetry={() => void loadWorkspace()} />}
        {/* Two columns, each as long as what's in it; one alone takes the whole width. */}
        <div className="flex flex-col gap-2.5 @3xl:flex-row @3xl:items-start">
          <div className="flex min-w-0 flex-1 flex-col gap-2.5 empty:hidden">
            {bots.length > 0 && (
              <Suspense>
                <BotsPanel bots={bots} />
              </Suspense>
            )}
          </div>
          <div className="flex min-w-0 flex-1 flex-col gap-2.5 empty:hidden">
            {known && (
              <Suspense>
                <ProjectsPanel listed={listed} needs={needs} ws={ws} />
              </Suspense>
            )}
            {known && inventory.size > 0 && <FleetPanel ws={ws} inventory={inventory} branches={context.branches} />}
            {known && context.loose.length > 0 && <LoosePanel loose={context.loose} />}
          </div>
        </div>
      </div>

      {/* Found after the page shows (nothing when none), so below everything that's already there. */}
      <SecretsToFix shows={(project) => personal || context.shows(project)} />
      <RecentlyDeleted shows={context.shows} />
    </AppShell>
  );
}

const PILL = "flex h-6 items-center gap-1.5 rounded-full border px-2.5 text-[11.5px] transition-colors duration-150 hover:bg-fg/[0.04]";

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
