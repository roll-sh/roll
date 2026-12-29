import { MoreHorizontal } from "lucide-react";
import { Suspense, useRef, useState, type MouseEvent } from "react";
import { Link } from "@/components/link";
import { onDemand } from "@/components/on-demand";
import type { Waiting } from "@/lib/home-waiting";
import type { Whose } from "@/lib/org-scope";
import type { ResourceKind, WorkspaceProject } from "@/lib/workspace-api";
import { useWorkspace } from "@/lib/workspace-store";
import { threadsOf, useAgents } from "./agents";
import { OwnerMark } from "./owner-mark";
import { ProjectIcon } from "./project-icon";
import { SideCard, useSideCard } from "./side-card";

/** A row's menu and its hover card, with their code loaded the first time one opens. */
const ProjectRowMenu = onDemand(() => import("./project-row-menu").then((m) => m.ProjectRowMenu));
const ProjectHover = onDemand(() => import("./project-hover").then((m) => m.ProjectHover));

/** The resource a page in the dashboard shows, from its address: a product's page for one of them. */
export function resourceAt(pathname: string, stream?: string): { kind: ResourceKind; ref: string } | null {
  const m = pathname.match(/^\/dashboard\/(redis|nosql|search|storage|apps)\/([^/]+)\/?$/);
  if (m) {
    const kind = ({ redis: "redis", nosql: "nosql", search: "search", storage: "bucket", apps: "service" } as const)[m[1] as "redis" | "nosql" | "search" | "storage" | "apps"];
    const ref = decodeURIComponent(m[2]);
    return ["visit", "alerts"].includes(ref) && kind === "service" ? null : { kind, ref };
  }
  // A repository's own pages light the project that holds it.
  const at = pathname.split("/").filter(Boolean);
  if (at.length > 1 && at[0] !== "dashboard") return { kind: "repo", ref: `${at[0]}/${at[1]}` };
  return pathname === "/dashboard/streams" && stream ? { kind: "stream", ref: stream } : null;
}

/**
 * A project's row, the height of a bot's: its icon at a face's size, its name, and what's up with
 * it. One that isn't the context's own wears its owner's picture on the icon's corner, with who
 * that is faintly under the name.
 */
export function ProjectItem({ project: p, base, inside, current, waits, whose, onTop, onReset }: { project: WorkspaceProject; base: string; inside: boolean; current: boolean; waits: Waiting; whose: Whose | null; onTop?: () => void; onReset?: () => void }) {
  const ws = useWorkspace();
  const ref = useRef<HTMLAnchorElement>(null);
  const more = useRef<HTMLButtonElement>(null);
  const card = useSideCard(ref);
  const [menu, setMenu] = useState<{ x: number; y: number } | "button" | null>(null);
  return (
    <>
      <Link
        ref={ref}
        href={base}
        aria-current={current ? "page" : undefined}
        aria-keyshortcuts="Alt+ArrowUp Alt+ArrowDown"
        onContextMenu={(e: MouseEvent) => {
          e.preventDefault();
          setMenu({ x: e.clientX, y: e.clientY });
        }}
        {...card.trigger}
        className={`flex h-9 items-center gap-2.5 rounded-lg px-2 text-[13px] outline-none transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent/60 motion-reduce:transition-none ${current ? "bg-fg/[0.06] text-fg inset-shadow-highlight" : inside ? "bg-fg/[0.03] text-fg" : "text-fg/90 hover:bg-fg/[0.035] hover:text-fg"}`}
      >
        <span className="relative grid w-[26px] shrink-0 place-items-center">
          <ProjectIcon project={p} className="size-6" />
          {whose && (
            <span className={`absolute -right-1.5 -bottom-1 bg-bg ring-2 ring-bg ${whose.kind === "org" ? "rounded-[24%]" : "rounded-full"}`}>
              <OwnerMark whose={whose} size={13} />
            </span>
          )}
        </span>
        <span className="min-w-0 flex-1">
          <span className="block truncate leading-4 font-medium">{p.name}</span>
          {whose && <span className="block truncate text-[10.5px] leading-[13px] text-subtle/80"><span className="sr-only">, </span>{whose.label}</span>}
        </span>
        {/* The "…" takes its place under the pointer. */}
        <span className={`flex shrink-0 items-center gap-1.5 text-[10.5px] text-subtle transition-opacity duration-150 group-focus-within/row:opacity-0 group-hover/row:opacity-0 ${menu ? "opacity-0" : ""}`}>
          <ProjectState project={p} staged={(ws.staged[p.id] ?? []).length} waits={waits} />
        </span>
      </Link>
      <button
        ref={more}
        type="button"
        aria-label={`${p.name}: more`}
        aria-haspopup="menu"
        onClick={() => setMenu("button")}
        className={`absolute top-1.5 right-1.5 grid size-6 place-items-center rounded-md text-muted transition-opacity duration-150 outline-none hover:bg-fg/[0.08] hover:text-fg focus-visible:opacity-100 focus-visible:ring-2 focus-visible:ring-accent/60 ${menu ? "opacity-100" : "opacity-0 group-hover/row:opacity-100"}`}
      >
        <MoreHorizontal className="size-3.5" />
      </button>
      {menu && (
        <Suspense fallback={null}>
          <ProjectRowMenu project={p} at={menu === "button" ? more.current : menu} onTop={onTop} onReset={onReset} onClose={() => setMenu(null)} />
        </Suspense>
      )}
      {card.open && !menu && ref.current && (
        <Suspense fallback={null}>
          <SideCard label={p.name} anchor={ref.current} {...card.surface}>
            <ProjectHover project={p} whose={whose} waits={waits} />
          </SideCard>
        </Suspense>
      )}
    </>
  );
}

/**
 * What a project's row (and its card on Home) says at its end, only when there's something: its open alerts nobody
 * acknowledged, else how many of its agents work, else the previews that need someone, else what's
 * staged. Its own component: the agents' state changes with every event they send, and only this
 * shows it, not the whole list.
 */
export function ProjectState({ project, staged, waits }: { project: WorkspaceProject; staged: number; waits: Waiting }) {
  const agents = useAgents();
  const n = waits.alerts.length;
  if (n)
    return (
      <>
        <i className="size-1.5 rounded-full bg-danger" />
        <span className="text-danger">{n === 1 ? "1 alert" : `${n} alerts`}</span>
      </>
    );
  const repos = new Set(project.resources.filter((r) => r.kind === "repo").map((r) => r.ref));
  const working = agents && repos.size ? threadsOf(agents, repos).filter((t) => t.status !== "idle").length : 0;
  if (working)
    return (
      <>
        <i className="pulse-dot size-1.5 rounded-full bg-accent" />
        <span className="text-muted">{working === 1 ? "1 agent" : `${working} agents`}</span>
      </>
    );
  if (waits.previews)
    return (
      <>
        <i className="size-1.5 rounded-full bg-accent" />
        <span className="text-fg/80">{waits.previews === 1 ? "1 preview" : `${waits.previews} previews`}</span>
      </>
    );
  if (staged)
    return (
      <>
        <i className="size-1.5 rounded-full bg-accent" />
        <span className="text-fg/80">{staged} staged</span>
      </>
    );
  return null;
}
