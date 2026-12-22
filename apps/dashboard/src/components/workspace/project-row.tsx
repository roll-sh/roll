import { useLocation } from "@tanstack/react-router";
import { Link } from "@/components/link";
import { NOTHING, useNeedsYou, type Waiting } from "@/lib/home-waiting";
import type { ResourceKind, WorkspaceProject } from "@/lib/workspace-api";
import { usd } from "@/lib/workspace-resources";
import { spendOf, useWorkspace } from "@/lib/workspace-store";
import { threadsOf, useAgents } from "./agents";
import { ProjectIcon } from "./project-icon";

export const projectRow = "flex items-center gap-2.5 rounded-lg border px-2 py-1.5 transition-colors duration-150 motion-reduce:transition-none";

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

/** A project in the sidebar: its icon and name, what it's doing or waits on, and its month's spend. */
export function ProjectRow({ project: p, pathname }: { project: WorkspaceProject; pathname: string }) {
  const stream = useLocation({ select: (l) => (l.search as { stream?: unknown }).stream });
  const here = resourceAt(pathname, typeof stream === "string" ? stream : undefined);
  const ws = useWorkspace();
  const needs = useNeedsYou();
  const base = `/dashboard/projects/${p.id}`;
  // Its own pages, or the page of a resource it holds (a Redis database, a bucket, a service).
  const inside = pathname === base || pathname.startsWith(`${base}/`) || (!!here && p.resources.some((r) => r.kind === here.kind && r.ref === here.ref));
  const active = pathname === base;
  const spend = spendOf(ws, p.resources);
  return (
    <Link
      href={base}
      className={`group/proj ${projectRow} ${ws.fresh?.has(p.id) ? "rise" : ""} ${active ? "border-line-2 bg-raised inset-shadow-highlight" : inside ? "border-transparent bg-fg/[0.03]" : "border-transparent hover:bg-fg/[0.03]"}`}
    >
      <ProjectIcon project={p} className="size-6" />
      <span className="min-w-0 flex-1 leading-tight">
        <span title={p.name} className="block truncate text-[12.5px] font-medium">{p.name}</span>
        <span className={`flex items-center gap-1 truncate text-[10.5px] ${inside ? "text-muted" : "text-subtle group-hover/proj:text-muted"}`}>
          <ProjectRowLine project={p} staged={(ws.staged[p.id] ?? []).length} waits={needs.get(p.id) ?? NOTHING} />
        </span>
      </span>
      <span className={`font-mono text-[10.5px] ${inside ? "text-muted" : "text-subtle group-hover/proj:text-muted"}`}>{p.resources.length ? `${spend.unread ? "≥ " : ""}${usd(spend.usd)}` : ""}</span>
    </Link>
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
