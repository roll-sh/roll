import { RollLogo } from "@roll/brand";
import { Bot, House, KeyRound, Plus, Search } from "lucide-react";
import { useLocation } from "@tanstack/react-router";
import { useEffect, useState, type ReactNode } from "react";
import { Link } from "@/components/link";
import { requestSignIn } from "@/lib/code-token";
import { toFix } from "@/lib/secrets-health";
import { cachedHealth } from "@/lib/secrets-health-cache";
import { hideAgents, showAgents, useAgentsSurface } from "@/lib/agents-surface";
import { monthOf, projectMonth, usd } from "@/lib/workspace-resources";
import { loadWorkspace, spendOf, useWorkspace } from "@/lib/workspace-store";
import { Skeleton } from "../loading";
import { useMarkState } from "../mark-state";
import { AccountMenu } from "./account";
import { ActiveElevations, ElevationOfferNote } from "./elevation";
import { liveThreads, SidebarAgents, threadsOf, useAgents } from "./agents";
import { openNewProject } from "./new-project-open";
import { ProjectIcon } from "./project-icon";

const row =
  "flex items-center gap-2.5 rounded-lg border px-2 py-1.5 transition-colors duration-150 motion-reduce:transition-none";

/**
 * The dashboard's sidebar: the nav (Agents is a row in it), the projects (their icons, what their
 * agents are doing, this month's spend; a project's repositories are on its canvas, so code has
 * no row of its own), the agents live right now, and the month's spend across
 * everything. Agents open over the page beside it, so the sidebar stays in reach; while they're
 * open theirs is the nav's current row, not the page's under them.
 */
export function Sidebar({ onSearch }: { onSearch: () => void }) {
  const ws = useWorkspace();
  const { state } = useMarkState();
  const pathname = useLocation({ select: (l) => l.pathname });
  const { open: agentsOpen } = useAgentsSurface();
  const month = monthOf(new Date());
  const all = ws.projects.flatMap((p) => p.resources);
  const total = spendOf(ws, all);

  return (
    <div className="flex h-full flex-col px-2.5 pt-3 pb-2.5">
      <div className="flex items-center gap-2 px-1.5 pb-2.5">
        <Link href="/dashboard" aria-label="roll home" className="py-0.5">
          <RollLogo state={state} size={17} />
        </Link>
      </div>

      <button
        onClick={onSearch}
        className="mb-4 flex h-7 items-center gap-2 rounded-lg border border-line bg-fg/[0.015] px-2 text-[12px] text-subtle transition-colors hover:border-line-2 hover:text-muted"
      >
        <Search className="size-3.5" />
        Search or ask…
        <kbd className="ml-auto font-mono text-[10px]">⌘K</kbd>
      </button>

      <SideLink href="/dashboard" icon={<House className="size-3.5" />} active={!agentsOpen && pathname === "/dashboard"}>
        Home
      </SideLink>
      <AgentsLink open={agentsOpen} />

      <Projects pathname={pathname} covered={agentsOpen} />
      <SidebarAgents />

      <Link
        href="/dashboard#usage"
        // Two lines: the month's spend and where it's heading, then how far through the month (the rest is on Home).
        title={`Day ${month.elapsed} of ${month.days} · on track for ≈ ${usd(projectMonth(total.usd, month))} by ${month.end}`}
        className="mt-auto block rounded-[10px] border border-line bg-sheet px-2.5 py-2 inset-shadow-highlight transition-colors hover:border-line-2"
      >
        <div className="flex h-[18px] items-center justify-between gap-2 text-[11px] text-muted">
          <span>{month.label}</span>
          {ws.status === "ready" ? (
            <span className="font-mono tabular-nums">
              <b className="text-[12.5px] font-semibold tracking-[-0.03em] text-fg">{usd(total.usd)}</b>
              <span className="text-subtle"> · ≈ {usd(projectMonth(total.usd, month))}</span>
            </span>
          ) : ws.status === "loading" ? (
            <Skeleton className="h-2.5 w-20" />
          ) : (
            <span className="font-mono text-subtle">—</span>
          )}
        </div>
        <MonthMeter elapsed={month.elapsed} days={month.days} />
      </Link>
      <ElevationOfferNote />
      <ActiveElevations />
      <AccountMenu />
    </div>
  );
}

/** How far through the month: spent (solid) and the rest of the month at that rate (hatched). */
function MonthMeter({ elapsed, days }: { elapsed: number; days: number }) {
  return (
    <div className="relative mt-2 h-1 overflow-hidden rounded-full bg-fg/[0.06]">
      <i className="absolute inset-0 rounded-full bg-[repeating-linear-gradient(135deg,color-mix(in_srgb,var(--fg)_25%,transparent)_0_1.5px,transparent_1.5px_4px)]" />
      <i
        className="absolute inset-y-0 left-0 rounded-full bg-fg shadow-[2px_0_0_var(--sheet)]"
        style={{ width: `${(elapsed / days) * 100}%` }}
      />
    </div>
  );
}

const navRow = (active: boolean) =>
  `flex h-7 items-center gap-2 rounded-md px-2 text-[12.5px] transition-colors ${active ? "bg-fg/[0.05] text-fg" : "text-muted hover:bg-fg/[0.03] hover:text-fg"}`;

function SideLink({ href, icon, active, children }: { href: string; icon: ReactNode; active: boolean; children: ReactNode }) {
  return (
    <Link href={href} onClick={() => hideAgents()} className={navRow(active)}>
      {icon}
      {children}
    </Link>
  );
}

/**
 * The agents' row in the nav: all of them, over the page (⌘J does the same), how many are live
 * (accent when one waits on you), and a new one. Current while the agents are open.
 */
function AgentsLink({ open }: { open: boolean }) {
  const data = useAgents();
  const live = data ? liveThreads(data) : [];
  const waiting = live.filter((t) => t.status === "waiting").length;
  return (
    <div className={`${navRow(open)} pr-1`}>
      <button
        onClick={() => showAgents({ kind: "canvas" })}
        aria-current={open ? "page" : undefined}
        title={waiting ? `${waiting} waiting for you (⌘J)` : live.length ? `${live.length} live (⌘J)` : "All agents (⌘J)"}
        className="flex h-full min-w-0 flex-1 items-center gap-2 text-left"
      >
        <Bot className="size-3.5" />
        Agents
        {live.length > 0 && <span className={`ml-auto font-mono text-[10.5px] tabular-nums ${waiting ? "text-accent" : "text-subtle"}`}>{live.length}</span>}
      </button>
      <button
        onClick={() => showAgents({ kind: "new" })}
        aria-label="New agent"
        title="New agent"
        className="grid size-5 shrink-0 place-items-center rounded-md text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg"
      >
        <Plus className="size-3.5" />
      </button>
    </div>
  );
}

/** `covered`: the agents are open over the page, so no project's row is the current one. */
function Projects({ pathname, covered }: { pathname: string; covered: boolean }) {
  const ws = useWorkspace();
  const agents = useAgents();

  return (
    <>
      <div className="mt-4 flex items-center justify-between px-2 pb-1 text-[11px] font-medium text-subtle">
        Projects
        <button
          onClick={openNewProject}
          aria-label="New project"
          title="New project"
          className="grid size-5 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg"
        >
          <Plus className="size-3.5" />
        </button>
      </div>
      <div className="-mx-0.5 flex min-h-0 flex-col gap-px overflow-y-auto px-0.5 [scrollbar-width:none]">
        {ws.status === "error" ? (
          /401|operator|token/i.test(ws.error ?? "") ? (
            <button onClick={requestSignIn} className="px-2 py-1.5 text-left text-[12px] text-muted hover:text-fg">
              Sign in to see your projects
            </button>
          ) : (
            // Short here (the page says why in full): what happened, and the way out.
            <p className="px-2 py-1.5 text-[12px] text-subtle" title={ws.error}>
              Projects didn&apos;t load.{" "}
              <button type="button" onClick={() => void loadWorkspace()} className="text-muted underline-offset-2 hover:text-fg hover:underline">
                Try again
              </button>
            </p>
          )
        ) : null}
        {ws.status === "loading" && <ProjectRowsSkeleton />}
        {ws.projects.map((p) => {
          const base = `/dashboard/projects/${p.id}`;
          const inside = pathname === base || pathname.startsWith(`${base}/`);
          const active = !covered && pathname === base;
          const secrets = pathname === `${base}/secrets`;
          const spend = spendOf(ws, p.resources);
          const staged = ws.staged[p.id] ?? [];
          const repos = new Set(p.resources.filter((r) => r.kind === "repo").map((r) => r.ref));
          const working = agents && repos.size ? threadsOf(agents, repos).filter((t) => t.status !== "idle").length : 0;
          return (
            <div key={p.id}>
            <Link
              href={base}
              onClick={() => hideAgents()}
              className={`group/proj ${row} ${active ? "border-line-2 bg-raised inset-shadow-highlight" : inside ? "border-transparent bg-fg/[0.03]" : "border-transparent hover:bg-fg/[0.03]"}`}
            >
              <ProjectIcon project={p} className="size-6" />
              <span className="min-w-0 flex-1 leading-tight">
                <span title={p.name} className="block truncate text-[12.5px] font-medium">{p.name}</span>
                <span className={`flex items-center gap-1 truncate text-[10.5px] ${inside ? "text-muted" : "text-subtle group-hover/proj:text-muted"}`}>
                  {working > 0 ? (
                    <>
                      <i className="pulse-dot size-1.5 rounded-full bg-accent" />
                      <span className="text-muted">
                        {working} {working === 1 ? "agent" : "agents"} working
                      </span>
                    </>
                  ) : staged.length ? (
                    <span className="text-accent">{staged.length} staged</span>
                  ) : p.resources.length ? (
                    `${p.resources.length} ${p.resources.length === 1 ? "resource" : "resources"}`
                  ) : (
                    "empty"
                  )}
                </span>
              </span>
              <span className={`font-mono text-[10.5px] ${inside ? "text-muted" : "text-subtle group-hover/proj:text-muted"}`}>{p.resources.length ? usd(spend.usd) : ""}</span>
            </Link>
            {inside && (
              <Link
                href={`${base}/secrets`}
                onClick={() => hideAgents()}
                className={`fade-in mt-px ml-[1.375rem] flex h-6 items-center gap-1.5 rounded-md border-l border-line-2 pl-3 text-[12px] transition-colors ${
                  secrets ? "text-fg" : "text-muted hover:text-fg"
                }`}
              >
                <KeyRound className={`size-3.5 ${secrets ? "text-accent" : ""}`} />
                Secrets
                <SecretsToFix project={p.id} at={pathname} />
              </Link>
            )}
            </div>
          );
        })}
        {ws.status === "ready" && !ws.projects.length && (
          <button
            onClick={openNewProject}
            className="rounded-lg border border-dashed border-line-2 px-2 py-2 text-left text-[12px] text-muted transition-colors hover:border-line-3 hover:text-fg"
          >
            Make your first project
          </button>
        )}
      </div>
    </>
  );
}

/** The project rows' places while the workspace loads: a row's height, icon and two lines. */
function ProjectRowsSkeleton() {
  return (
    <div aria-hidden className="skeleton-in flex flex-col gap-px">
      {[52, 36].map((w) => (
        <div key={w} className={`${row} border-transparent`}>
          <Skeleton className="size-6 shrink-0 rounded-md" />
          <span className="flex h-[28.75px] flex-1 flex-col justify-center gap-1">
            <Skeleton className="h-2.5" style={{ width: `${w}%` }} />
            <Skeleton className="h-2 w-1/4 opacity-70" />
          </span>
        </div>
      ))}
    </div>
  );
}

/** How many of a project's secrets findings need fixing now (open critical and serious ones), looked at
 *  again as the page changes (at most every 30 seconds); nothing while it's none or can't be read. */
function SecretsToFix({ project, at }: { project: string; at: string }) {
  const [n, setN] = useState(0);
  useEffect(() => {
    let live = true;
    cachedHealth(project).then(
        (found) => live && setN(toFix(found).length),
        () => live && setN(0),
      );
    return () => {
      live = false;
    };
  }, [project, at]);
  if (!n) return null;
  return (
    <span className="ml-auto mr-1 grid h-4 min-w-4 place-items-center rounded-full bg-danger/15 px-1 font-mono text-[10px] text-danger tabular-nums" title={`${n} to fix now: open Health`}>
      {n}
    </span>
  );
}
