import { House, Plus } from "lucide-react";
import { Link } from "@/components/link";
import { tally } from "@/lib/home-overview";
import { formatUsd } from "@/lib/billing-api";
import type { ContextBilling } from "@/lib/billing-summary";
import { monthView, usdOf } from "@/lib/billing-view";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { monthOf, projectMonth, resourceKey, usd } from "@/lib/workspace-resources";
import { spendOf, type WorkspaceState } from "@/lib/workspace-store";
import { Skeleton } from "../loading";
import { ConnectAgent } from "./connect-agent";
import { openNewProject } from "./new-project-open";
import { ProjectIcon } from "./project-icon";

const SHOWN_ICONS = 4;
const DIVIDER = "h-4 w-px shrink-0 bg-line-2";
const STAT = "flex shrink-0 items-center gap-1.5 text-[12px] font-normal text-muted";
const FIGURE = "font-mono text-[11.5px] font-medium text-fg tabular-nums";

/**
 * Home's place in the top bar: the page's tile and name, then the workspace as three small
 * readings rather than a sentence: the projects by their icons, the resources by state (each
 * with its dot), and the month as a ring of how far through it is beside what it has cost.
 * The readings leave from the right as the window narrows; nothing wraps.
 */
export function HomeCrumb({ ws, projects, billing, personal }: { ws: WorkspaceState; projects: WorkspaceProject[]; billing: ContextBilling; personal: boolean }) {
  const month = monthOf(new Date());
  // The context's own (lib/org-scope.ts): its projects' resources, and in the personal context
  // what's on no project too (an org's resources are always on one of its projects).
  const onProjects = new Set(projects.flatMap((p) => p.resources.map(resourceKey)));
  const placed = new Set(ws.projects.flatMap((p) => p.resources.map(resourceKey)));
  const t = tally([...ws.inventory].filter(([k]) => onProjects.has(k) || (personal && !placed.has(k))).map(([, v]) => v));
  const sum = spendOf(ws, projects.flatMap((p) => p.resources));
  const estimate = sum.usd;
  const billed = billing.status === "ready" ? billing.summary : null;
  const spent = billed ? formatUsd(billed.usage_usd) : `${sum.unread ? "≥ " : ""}${usd(estimate)}`;
  const heading = billed ? formatUsd(usdOf(monthView(billed, Date.now()).projected)) : usd(projectMonth(estimate, month));
  return (
    <span className="flex min-w-0 items-center gap-3.5">
      <span className="flex shrink-0 items-center gap-2">
        <span aria-hidden className="grid size-6 place-items-center rounded-md border border-line-2 bg-raised text-fg inset-shadow-highlight">
          <House className="size-3.5" />
        </span>
        <span className="text-[13px] font-semibold tracking-[-0.015em]">Home</span>
      </span>

      {ws.status === "loading" && <Skeleton className="h-2.5 w-64 max-lg:hidden" />}

      {ws.status === "ready" && (
        <>
          <i aria-hidden className={`${DIVIDER} max-md:hidden`} />
          <span className={`${STAT} max-md:hidden`}>
            {projects.length > 0 && (
              <span aria-hidden className="flex items-center pl-1">
                {projects.slice(0, SHOWN_ICONS).map((p) => (
                  // Each over the one before, parted by the bar's own colour.
                  <span key={p.id} className="-ml-1 rounded-[30%] bg-canvas p-px">
                    <ProjectIcon project={p} className="size-[18px]" />
                  </span>
                ))}
              </span>
            )}
            <b className={FIGURE}>{projects.length}</b>
            {projects.length === 1 ? "project" : "projects"}
          </span>

          <i aria-hidden className={`${DIVIDER} max-lg:hidden`} />
          <span className={`${STAT} gap-3 max-lg:hidden`}>
            {t.total === 0 && (
              <>
                <b className={FIGURE}>0</b>resources
              </>
            )}
            {t.running > 0 && (
              <span className="flex items-center gap-1.5">
                <i aria-hidden className="size-1.5 rounded-full bg-ok" />
                <b className={FIGURE}>{t.running}</b>running
              </span>
            )}
            {t.asleep > 0 && (
              <span className="flex items-center gap-1.5">
                <i aria-hidden className="size-1.5 rounded-full bg-subtle" />
                <b className={FIGURE}>{t.asleep}</b>asleep
              </span>
            )}
            {t.failing > 0 && (
              <span className="flex items-center gap-1.5 text-danger">
                <i aria-hidden className="size-1.5 rounded-full bg-danger" />
                <b className="font-mono text-[11.5px] font-medium tabular-nums">{t.failing}</b>failing
              </span>
            )}
          </span>

          <i aria-hidden className={`${DIVIDER} max-xl:hidden`} />
          <Link
            href={billing.status === "ready" ? billing.href : "/dashboard#usage"}
            title={`${month.label}: day ${month.elapsed} of ${month.days} · on track for ≈ ${heading} by ${month.end}`}
            className={`${STAT} gap-2 rounded-md transition-colors duration-150 hover:text-fg max-xl:hidden`}
          >
            <MonthRing elapsed={month.elapsed} days={month.days} />
            <b className={FIGURE}>{spent}</b>
            {month.label}
          </Link>
        </>
      )}
    </span>
  );
}

/** How far through the month it is, as a ring. */
function MonthRing({ elapsed, days }: { elapsed: number; days: number }) {
  const r = 6;
  const around = 2 * Math.PI * r;
  return (
    <svg aria-hidden viewBox="0 0 16 16" className="size-4 -rotate-90">
      <circle cx="8" cy="8" r={r} fill="none" strokeWidth="2" className="stroke-fg/12" />
      <circle cx="8" cy="8" r={r} fill="none" strokeWidth="2" strokeLinecap="round" strokeDasharray={`${(elapsed / days) * around} ${around}`} className="stroke-fg/70" />
    </svg>
  );
}

/**
 * Home's buttons, at the bar's right: connect an agent (first, and the filled one, until something
 * is connected), then a new project.
 */
export function HomeActions({ connected }: { connected: boolean }) {
  return (
    <>
      <ConnectAgent prominent={!connected} />
      <NewProject />
    </>
  );
}

function NewProject() {
  return (
    <button
      onClick={openNewProject}
      aria-label="New project"
      className="flex h-7 shrink-0 items-center gap-1.5 rounded-lg border border-line-2 bg-raised px-2.5 text-[12px] font-medium text-fg inset-shadow-highlight transition-colors duration-150 hover:border-line-3"
    >
      <Plus className="size-3.5" />
      <span className="max-sm:hidden">New project</span>
    </button>
  );
}
