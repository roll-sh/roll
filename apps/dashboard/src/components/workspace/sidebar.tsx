import { Bot, House, Inbox, Plus, Search } from "lucide-react";
import { useLocation } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { Link } from "@/components/link";
import { requestSignIn } from "@/lib/code-token";
import { agentsHref, showAgents, viewFromPath } from "@/lib/agents-surface";
import { openAgentsWindow } from "@/lib/desktop";
import { useInboxCount } from "@/lib/inbox-count";
import { monthOf, projectMonth, usd } from "@/lib/workspace-resources";
import type { ResourceKind, WorkspaceProject } from "@/lib/workspace-api";
import { liveFeed, loadWorkspace, spendOf, useWorkspace } from "@/lib/workspace-store";
import { NOTHING, useNeedsYou, type Waiting } from "@/lib/home-waiting";
import { projectInScope, useOrgs } from "@/lib/org-scope";
import { formatUsd, type BillingSummary } from "@/lib/billing-api";
import { useContextBilling } from "@/lib/billing-summary";
import { isInternal, monthName, monthView, planLabel, ratio, usdOf } from "@/lib/billing-view";
import { OrgSwitcher } from "./org-switcher";
import { Skeleton } from "../loading";
import { MarkLogo } from "../mark-state";
import { AccountMenu } from "./account";
import { ActiveElevations, ElevationOfferNote } from "./elevation-notes";
import { liveThreads, threadsOf, useAgents } from "./agents";
import { openNewProject } from "./new-project-open";
import { ProjectIcon } from "./project-icon";
import { SidebarBots } from "../bots/sidebar-bots";
import { SidebarShortcuts } from "./shortcuts";

const row =
  "flex items-center gap-2.5 rounded-lg border px-2 py-1.5 transition-colors duration-150 motion-reduce:transition-none";

/**
 * The dashboard's sidebar: the nav (Agents is a row in it), the projects (their icons, what their
 * agents are doing, this month's spend; a project's repositories are on its canvas, so code has
 * no row of its own), the bots as teammates (each one's living head and what it's doing; a bot
 * opens in the teammate panel beside the page), and the month's spend across everything.
 */
export function Sidebar({ onSearch }: { onSearch: (from: HTMLElement) => void }) {
  const ws = useWorkspace();
  const pathname = useLocation({ select: (l) => l.pathname });
  const agentsOpen = viewFromPath(pathname) !== null;
  const month = monthOf(new Date());
  const { scope } = useOrgs();
  // The context's month: billing's own figures, else the workspace's estimate of its projects.
  const billing = useContextBilling();
  const all = ws.projects.filter((p) => projectInScope(p, scope)).flatMap((p) => p.resources);
  const total = spendOf(ws, all);

  return (
    <div className="flex h-full flex-col px-2.5 pt-3 pb-2.5 desktop:pt-0">
      {/* The desktop app's traffic lights and window controls are here (window-controls.tsx). */}
      <div data-titlebar className="hidden h-14 shrink-0 desktop:block" />
      <div className="relative flex items-center gap-1.5 pb-2.5 pl-1.5">
        <Link href="/dashboard" aria-label="roll home" className="inline-flex items-center min-h-6 shrink-0 py-0.5">
          <MarkLogo size={17} />
        </Link>
        <span aria-hidden className="text-[13px] text-line-3 select-none">
          /
        </span>
        <OrgSwitcher />
      </div>

      <button
        onClick={(e) => onSearch(e.currentTarget)}
        className="mb-4 flex h-7 items-center gap-2 rounded-lg border border-line bg-fg/[0.015] px-2 text-[12px] text-subtle transition-colors hover:border-line-2 hover:text-muted"
      >
        <Search className="size-3.5" />
        Search or ask…
        <kbd className="ml-auto font-mono text-[10px]">⌘K</kbd>
      </button>

      <SideLink href="/dashboard" icon={<House className="size-3.5" />} active={pathname === "/dashboard"}>
        Home
      </SideLink>
      <InboxLink active={pathname === "/dashboard/inbox"} />
      <AgentsLink open={agentsOpen} />

      <Projects pathname={pathname} />
      <SidebarShortcuts pathname={pathname} />
      <SidebarBots />

      {billing.status === "ready" ? (
        <BilledMonth summary={billing.summary} href={billing.href} />
      ) : (
        <Link
          href="/dashboard#usage"
          // Two lines: the month's spend and where it's heading, then how far through the month (the rest is on Home).
          title={`Day ${month.elapsed} of ${month.days} · on track for ≈ ${usd(projectMonth(total.usd, month))} by ${month.end}`}
          className={MONTH_CARD}
        >
          <div className="flex h-[18px] items-center justify-between gap-2 text-[11px] text-muted">
            <span>{month.label}</span>
            {ws.status === "ready" && billing.status !== "loading" ? (
              <span className="font-mono tabular-nums">
                <b className="text-[12.5px] font-semibold tracking-[-0.03em] text-fg" title={total.unread ? "Some resources' spend couldn't be read: at least this" : undefined}>
                  {total.unread ? "≥ " : ""}
                  {usd(total.usd)}
                </b>
                <span className="text-subtle"> · ≈ {usd(projectMonth(total.usd, month))}</span>
              </span>
            ) : ws.status === "loading" || billing.status === "loading" ? (
              <Skeleton className="h-2.5 w-20" />
            ) : (
              <span className="font-mono text-subtle">—</span>
            )}
          </div>
          <MonthMeter elapsed={month.elapsed} days={month.days} />
        </Link>
      )}
      <ElevationOfferNote />
      <ActiveElevations />
      <AccountMenu />
    </div>
  );
}

const MONTH_CARD = "mt-auto block rounded-[10px] border border-line bg-sheet px-2.5 py-2 inset-shadow-highlight transition-colors hover:border-line-2";

/**
 * The context's month as billing has it (docs/billing.md): what's used and where it's heading,
 * then the included usage as the meter (solid as it's used); past it, the overage. Opens billing.
 */
function BilledMonth({ summary, href }: { summary: BillingSummary; href: string }) {
  const v = monthView(summary, Date.now());
  const label = monthName(summary.period).split(" ")[0];
  const over = v.overage > 0n;
  // A failed payment is said on every page, not only on billing's (it falls back in days).
  const failed = summary.past_due_since != null;
  const alarm = failed || summary.capped;
  // roll's own: usage at list price, never charged; no included usage to fill.
  const internal = isInternal(summary);
  return (
    <Link
      href={href}
      title={
        internal
          ? `${formatUsd(summary.usage_usd)} used on ${planLabel(summary)}, never charged · ≈ ${formatUsd(usdOf(v.projected))} by the month's end`
          : `${formatUsd(summary.usage_usd)} of ${formatUsd(summary.included_usd)} included on ${summary.plan_name} · ≈ ${formatUsd(usdOf(v.projected))} by the month's end${failed ? " · the last payment failed" : ""}${summary.capped ? (summary.plan === "free" ? " · free's included usage used up" : " · at the spend cap") : ""}`
      }
      className={MONTH_CARD}
    >
      <div className="flex h-[18px] items-center justify-between gap-2 text-[11px] text-muted">
        <span className="truncate">
          {label} · {planLabel(summary)}
        </span>
        <b className="shrink-0 font-mono text-[12.5px] font-semibold tracking-[-0.03em] text-fg tabular-nums">{formatUsd(summary.usage_usd)}</b>
      </div>
      <div className="relative mt-2 h-1 overflow-hidden rounded-full bg-fg/[0.06]">
        <i
          className={`absolute inset-y-0 left-0 rounded-full ${summary.capped ? "bg-danger" : "bg-fg"}`}
          style={{ width: `${internal ? 0 : Math.min(1, ratio(v.usage, v.included || 1n)) * 100}%` }}
        />
      </div>
      <div className={`mt-1.5 truncate text-[10.5px] ${alarm ? "text-danger" : "text-subtle"}`}>
        {internal
          ? "Never charged: $0.00 due"
          : failed
          ? "Payment failed: pay in billing"
          : summary.capped
            ? summary.plan === "free"
              ? "Free's usage used up: machines asleep"
              : "At the spend cap: machines asleep"
            : over
              ? `${formatUsd(summary.overage_usd)} past included`
              : `≈ ${formatUsd(usdOf(v.projected))} by the month's end`}
      </div>
    </Link>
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
    <Link href={href} className={navRow(active)}>
      {icon}
      {children}
    </Link>
  );
}

/** The inbox's row in the nav, with how many of its rows are unread. */
function InboxLink({ active }: { active: boolean }) {
  const unread = useInboxCount();
  return (
    <SideLink href="/dashboard/inbox" icon={<Inbox className="size-3.5" />} active={active}>
      Inbox
      {unread > 0 && (
        <span className="ml-auto font-mono text-[11px] text-muted tabular-nums" aria-label={`${unread} unread`}>
          {unread > 99 ? "99+" : unread}
        </span>
      )}
    </SideLink>
  );
}

/**
 * The Agents row opens the canvas (⌘J), shows how many are live and offers a new agent.
 * It stays current on every view of the agents page.
 */
function AgentsLink({ open }: { open: boolean }) {
  const search = useLocation({ select: (l) => l.searchStr ?? "" });
  const data = useAgents();
  const live = data ? liveThreads(data) : [];
  const waiting = live.filter((t) => t.status === "waiting").length;
  return (
    <div className={`${navRow(open)} pr-1`}>
      <Link
        href={agentsHref({ kind: "canvas" }, search)}
        onClick={(e) => {
          if (e.button === 0 && !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey && openAgentsWindow({ kind: "canvas" })) e.preventDefault();
        }}
        aria-current={open ? "page" : undefined}
        title={waiting ? `${waiting} waiting for you (⌘J)` : live.length ? `${live.length} live (⌘J)` : "All agents (⌘J)"}
        className="flex h-full min-w-0 flex-1 items-center gap-2 text-left"
      >
        <Bot className="size-3.5" />
        Agents
        {live.length > 0 && <span className={`ml-auto font-mono text-[10.5px] tabular-nums ${waiting ? "text-accent" : "text-subtle"}`}>{live.length}</span>}
      </Link>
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

/** The resource a page in the dashboard shows, from its address: a product's page for one of them. */
export function resourceAt(pathname: string, stream?: string): { kind: ResourceKind; ref: string } | null {
  const m = pathname.match(/^\/dashboard\/(redis|nosql|search|storage|apps)\/([^/]+)\/?$/);
  if (m) {
    const kind = ({ redis: "redis", nosql: "nosql", search: "search", storage: "bucket", apps: "service" } as const)[m[1] as "redis" | "nosql" | "search" | "storage" | "apps"];
    const ref = decodeURIComponent(m[2]);
    return ["visit", "alerts"].includes(ref) && kind === "service" ? null : { kind, ref };
  }
  return pathname === "/dashboard/streams" && stream ? { kind: "stream", ref: stream } : null;
}

function Projects({ pathname }: { pathname: string }) {
  const stream = useLocation({ select: (l) => (l.search as { stream?: unknown }).stream });
  const here = resourceAt(pathname, typeof stream === "string" ? stream : undefined);
  const ws = useWorkspace();
  const needs = useNeedsYou();
  const { scope } = useOrgs();
  const projects = ws.projects.filter((p) => projectInScope(p, scope));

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
        {ws.live === "paused" && (
          <p className="px-2 text-[11px] text-subtle">
            Live updates paused.{" "}
            <button type="button" onClick={() => liveFeed.retry()} className="text-muted underline-offset-2 hover:text-fg hover:underline">
              Retry
            </button>
          </p>
        )}
        {projects.map((p) => {
          const base = `/dashboard/projects/${p.id}`;
          // Its own pages, or the page of a resource it holds (a Redis database, a bucket, a service).
          const inside = pathname === base || pathname.startsWith(`${base}/`) || (!!here && p.resources.some((r) => r.kind === here.kind && r.ref === here.ref));
          const active = pathname === base;
          const spend = spendOf(ws, p.resources);
          const staged = ws.staged[p.id] ?? [];
          const waits = needs.get(p.id) ?? NOTHING;
          return (
            <Link
              key={p.id}
              href={base}
              className={`group/proj ${row} ${ws.fresh?.has(p.id) ? "rise" : ""} ${active ? "border-line-2 bg-raised inset-shadow-highlight" : inside ? "border-transparent bg-fg/[0.03]" : "border-transparent hover:bg-fg/[0.03]"}`}
            >
              <ProjectIcon project={p} className="size-6" />
              <span className="min-w-0 flex-1 leading-tight">
                <span title={p.name} className="block truncate text-[12.5px] font-medium">{p.name}</span>
                <span className={`flex items-center gap-1 truncate text-[10.5px] ${inside ? "text-muted" : "text-subtle group-hover/proj:text-muted"}`}>
                  <ProjectRowLine project={p} staged={staged.length} waits={waits} />
                </span>
              </span>
              <span className={`font-mono text-[10.5px] ${inside ? "text-muted" : "text-subtle group-hover/proj:text-muted"}`}>{p.resources.length ? `${spend.unread ? "≥ " : ""}${usd(spend.usd)}` : ""}</span>
            </Link>
          );
        })}
        {ws.status === "ready" && !projects.length && (
          <button
            onClick={openNewProject}
            className="rounded-lg border border-dashed border-line-2 px-2 py-2 text-left text-[12px] text-muted transition-colors hover:border-line-3 hover:text-fg"
          >
            {ws.projects.length ? "No projects here yet. Make one" : "Make your first project"}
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

/**
 * A project row's second line: its open alerts nobody acknowledged, else how many of its agents
 * work, else the previews that need someone, else what's staged, else what it holds. Its own component: the agents' state changes with every event they send, and only this
 * line shows it, not the whole list.
 */
function ProjectRowLine({ project, staged, waits }: { project: WorkspaceProject; staged: number; waits: Waiting }) {
  const agents = useAgents();
  if (waits.alerts.length)
    return (
      <>
        <i className="size-1.5 rounded-full bg-danger" />
        <span className="text-danger">{waits.alerts.length === 1 ? "1 alert open" : `${waits.alerts.length} alerts open`}</span>
      </>
    );
  const repos = new Set(project.resources.filter((r) => r.kind === "repo").map((r) => r.ref));
  const working = agents && repos.size ? threadsOf(agents, repos).filter((t) => t.status !== "idle").length : 0;
  if (working > 0)
    return (
      <>
        <i className="pulse-dot size-1.5 rounded-full bg-accent" />
        <span className="text-muted">
          {working} {working === 1 ? "agent" : "agents"} working
        </span>
      </>
    );
  // The accent as a dot, the words in the row's own colour: 10.5 px accent text over a selected
  // row is under 4.5:1 in light (#2065df on #eaeaeb), as "agents working" already does it.
  if (waits.previews)
    return (
      <>
        <i className="size-1.5 rounded-full bg-accent" />
        <span className="text-fg/80">{waits.previews === 1 ? "1 preview needs you" : `${waits.previews} previews need you`}</span>
      </>
    );
  if (staged)
    return (
      <>
        <i className="size-1.5 rounded-full bg-accent" />
        <span className="text-fg/80">{staged} staged</span>
      </>
    );
  const n = project.resources.length;
  return <>{n ? `${n} ${n === 1 ? "resource" : "resources"}` : "empty"}</>;
}
