import { Bot, ChevronDown, ChevronRight, House, Inbox, MoreHorizontal, Plus, Search, SlidersHorizontal } from "lucide-react";
import { useLocation } from "@tanstack/react-router";
import { Suspense, useEffect, useRef, useState, type MouseEvent, type ReactNode } from "react";
import { Link } from "@/components/link";
import { onDemand } from "@/components/on-demand";
import { useSession } from "@/lib/accounts-session";
import { arrange, inOrder, placedAfter, useArranged } from "@/lib/arrange";
import { requestSignIn } from "@/lib/code-token";
import { agentsHref, viewFromPath } from "@/lib/agents-surface";
import { openAgentsWindow } from "@/lib/desktop";
import { useInboxCount } from "@/lib/inbox-count";
import type { Org } from "@/lib/orgs-api";
import type { ResourceKind, WorkspaceProject } from "@/lib/workspace-api";
import { liveFeed, loadWorkspace, useWorkspace } from "@/lib/workspace-store";
import { NOTHING, useNeedsYou, type Waiting } from "@/lib/home-waiting";
import { projectInScope, useOrgs, whoseProject, type Whose } from "@/lib/org-scope";
import { inOwnView, useShortcuts } from "@/lib/shortcuts";
import { useContextBilling } from "@/lib/billing-summary";
import { OrgSwitcher } from "./org-switcher";
import { Skeleton } from "../loading";
import { MarkLogo } from "../mark-state";
import { AccountMenu } from "./account";
import { ActiveElevations, ElevationOfferNote } from "./elevation-notes";
import { liveThreads, threadsOf, useAgents } from "./agents";
import { openNewProject } from "./new-project-open";
import { OwnerMark } from "./owner-mark";
import { ProjectIcon } from "./project-icon";
import { SidebarBots } from "../bots/sidebar-bots";
import { useReorder } from "./reorder";
import { SidebarShortcuts } from "./shortcuts";
import { SideCard, useSideCard } from "./side-card";

/**
 * The dashboard's sidebar, as little as it can be: three places to go, the bots by name, the
 * projects behind one row, and who's signed in. Search is the icon at the top (⌘K); the month's
 * spend is on Home and in the account's menu, and here only when it stopped something.
 */
export function Sidebar({ onSearch }: { onSearch: (from: HTMLElement) => void }) {
  const pathname = useLocation({ select: (l) => l.pathname });
  return (
    <div className="flex h-full flex-col px-2.5 pt-3 pb-2.5 desktop:pt-0">
      {/* The desktop app's traffic lights and window controls are here (window-controls.tsx). */}
      <div data-titlebar className="hidden h-14 shrink-0 desktop:block" />
      <div className="relative flex shrink-0 items-center gap-1.5 pb-4 pl-1.5">
        <Link href="/dashboard" aria-label="roll home" className="inline-flex items-center min-h-6 shrink-0 py-0.5">
          <MarkLogo size={17} />
        </Link>
        <span aria-hidden className="text-[13px] text-line-3 select-none">
          /
        </span>
        <OrgSwitcher />
        <button
          type="button"
          onClick={(e) => onSearch(e.currentTarget)}
          aria-label="Search or ask"
          title="Search or ask (⌘K)"
          className="grid size-7 shrink-0 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.05] hover:text-fg"
        >
          <Search className="size-4" />
        </button>
      </div>

      <nav aria-label="Main" className="flex shrink-0 flex-col gap-0.5">
        <SideLink href="/dashboard" icon={<House className="size-4" />} active={pathname === "/dashboard"}>
          Home
        </SideLink>
        <InboxLink active={pathname === "/dashboard/inbox"} />
        <AgentsLink open={viewFromPath(pathname) !== null} />
      </nav>

      {/* One scroller for everything that grows. It fades out over its last 20 px, which its padding clears at the end of the list. */}
      <div data-scroll className="mt-6 flex min-h-0 flex-1 flex-col gap-5 overflow-y-auto pb-5 [mask-image:linear-gradient(to_bottom,black_calc(100%-20px),transparent)] [scrollbar-width:none]">
        <SidebarBots />
        <Projects pathname={pathname} />
      </div>

      <BillingTrouble />
      <ElevationOfferNote />
      <ActiveElevations />
      <AccountMenu />
    </div>
  );
}

/** Billing, only when it needs someone: a payment failed, or the machines sleep because the month's usage ran out. */
function BillingTrouble() {
  const billing = useContextBilling();
  if (billing.status !== "ready") return null;
  const { past_due_since, capped, plan } = billing.summary;
  if (past_due_since == null && !capped) return null;
  return (
    <Link href={billing.href} className="block shrink-0 rounded-lg px-2 py-1.5 text-[12px] text-danger transition-colors hover:bg-fg/[0.03]">
      {past_due_since != null ? "Payment failed: pay in billing" : plan === "free" ? "Free's usage used up: machines asleep" : "At the spend cap: machines asleep"}
    </Link>
  );
}

const navRow = (active: boolean) =>
  `flex h-8 items-center gap-2.5 rounded-lg px-2 text-[13px] transition-colors ${active ? "bg-fg/[0.06] text-fg" : "text-muted hover:bg-fg/[0.03] hover:text-fg"}`;

function SideLink({ href, icon, active, children }: { href: string; icon: ReactNode; active: boolean; children: ReactNode }) {
  return (
    <Link href={href} aria-current={active ? "page" : undefined} className={navRow(active)}>
      <Slot>{icon}</Slot>
      {children}
    </Link>
  );
}

/** An icon in the width of a bot's face, so every name in the sidebar starts on one line. */
const Slot = ({ children }: { children: ReactNode }) => <span className="grid w-[26px] shrink-0 place-items-center">{children}</span>;

/** The inbox's row in the nav, with how many of its rows are unread. */
function InboxLink({ active }: { active: boolean }) {
  const unread = useInboxCount();
  return (
    <SideLink href="/dashboard/inbox" icon={<Inbox className="size-4" />} active={active}>
      Inbox
      {unread > 0 && (
        <span className="ml-auto font-mono text-[11px] text-muted tabular-nums" aria-label={`${unread} unread`}>
          {unread > 99 ? "99+" : unread}
        </span>
      )}
    </SideLink>
  );
}

/** The Agents row opens the canvas (⌘J), with how many wait for the viewer. It stays current on every view of the agents page. */
function AgentsLink({ open }: { open: boolean }) {
  const search = useLocation({ select: (l) => l.searchStr ?? "" });
  const data = useAgents();
  const waiting = data ? liveThreads(data).filter((t) => t.status === "waiting").length : 0;
  return (
    <Link
      href={agentsHref({ kind: "canvas" }, search)}
      onClick={(e) => {
        if (e.button === 0 && !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey && openAgentsWindow({ kind: "canvas" })) e.preventDefault();
      }}
      aria-current={open ? "page" : undefined}
      title={waiting ? `${waiting} waiting for you (⌘J)` : "All agents (⌘J)"}
      className={navRow(open)}
    >
      <Slot>
        <Bot className="size-4" />
      </Slot>
      Agents
      {waiting > 0 && (
        <span className="ml-auto font-mono text-[11px] text-accent tabular-nums" aria-label={`${waiting} waiting for you`}>
          {waiting}
        </span>
      )}
    </Link>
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

/** How many projects show before "N more"; one or two over, and they all do. */
const FIRST = 5;
/** Whether the viewer keeps the projects open, in this browser. */
const OPEN = "roll.sidebar.projects";

/** A row's menu and its hover card, with their code loaded the first time one opens. */
const ProjectRowMenu = onDemand(() => import("./project-row-menu").then((m) => m.ProjectRowMenu));
const OwnViewMenu = onDemand(() => import("./own-view-menu").then((m) => m.OwnViewMenu));
const ProjectHover = onDemand(() => import("./project-hover").then((m) => m.ProjectHover));

/**
 * The projects behind one row, shut until the viewer opens it (Home lists them all): shut, a dot
 * says one of them has an alert or a preview waiting, and only the project they're in shows, so the
 * sidebar always says where they are.
 */
function Projects({ pathname }: { pathname: string }) {
  const [open, setOpen] = useState(false);
  useEffect(() => {
    try {
      setOpen(localStorage.getItem(OPEN) === "1");
    } catch {}
  }, []);
  const ws = useWorkspace();
  const needs = useNeedsYou();
  const waits = ws.projects.map((p) => needs.get(p.id) ?? NOTHING);
  const alerts = waits.some((w) => w.alerts.length > 0);
  const toggle = () => {
    setOpen(!open);
    try {
      localStorage.setItem(OPEN, open ? "0" : "1");
    } catch {}
  };
  return (
    <section aria-label="Projects">
      <div className="flex items-center gap-1">
        <button type="button" onClick={toggle} aria-expanded={open} className="flex h-7 min-w-0 flex-1 items-center gap-1.5 rounded-md px-2 text-left text-[11px] font-medium text-subtle transition-colors hover:text-fg">
          Projects
          <ChevronRight className={`size-3.5 transition-transform duration-200 motion-reduce:transition-none ${open ? "rotate-90" : ""}`} />
          {!open && (alerts || waits.some((w) => w.previews > 0)) && <i role="img" aria-label={alerts ? "An alert is open" : "A preview needs you"} className={`size-1.5 rounded-full ${alerts ? "bg-danger" : "bg-accent"}`} />}
        </button>
        {open && (
          <button onClick={openNewProject} aria-label="New project" title="New project" className="mr-2 grid size-5 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg">
            <Plus className="size-3.5" />
          </button>
        )}
      </div>
      <div className="flex flex-col gap-4">
        <ProjectRows pathname={pathname} open={open} />
        {open && <SidebarShortcuts pathname={pathname} />}
      </div>
    </section>
  );
}

/**
 * Every project the viewer reaches, in one list: the context's first (and what they show in their
 * own), then the rest behind "N more", each saying whose it is. They drag any of them where they
 * want it (`useReorder`), each context keeping its own order.
 */
function ProjectRows({ pathname, open }: { pathname: string; open: boolean }) {
  const stream = useLocation({ select: (l) => (l.search as { stream?: unknown }).stream });
  const here = resourceAt(pathname, typeof stream === "string" ? stream : undefined);
  const ws = useWorkspace();
  const needs = useNeedsYou();
  const orgs = useOrgs();
  const session = useSession();
  const me = session.status === "signed_in" ? session.user : null;
  const kept = useShortcuts([ws.projects, orgs.orgs]);
  const [picking, setPicking] = useState<Element | null>(null);
  const [all, setAll] = useState(false);
  const list = `projects:${orgs.scope}`;
  const placed = useArranged(list);
  // What was on screen when something was moved stays on screen: a row put last doesn't slip behind "N more".
  const [held, setHeld] = useState<{ list: string; ids: readonly string[] }>({ list, ids: [] });

  /** One of the context's own, or shown there (its whole org, or the project itself): the list leads with these. */
  const leads = (p: WorkspaceProject) => projectInScope(p, orgs.scope) || (orgs.scope === "personal" && inOwnView(p, kept.list));
  const natural = [...ws.projects.filter((p) => projectInScope(p, orgs.scope)), ...ws.projects.filter((p) => !projectInScope(p, orgs.scope) && leads(p)), ...ws.projects.filter((p) => !leads(p))];
  const rows = inOrder(natural, placed, (p) => p.id).map((p) => {
    const base = `/dashboard/projects/${p.id}`;
    return {
      project: p,
      base,
      // Its own pages, or the page of a resource it holds (a Redis database, a bucket, a service).
      inside: pathname === base || pathname.startsWith(`${base}/`) || (!!here && p.resources.some((r) => r.kind === here.kind && r.ref === here.ref)),
      waits: needs.get(p.id) ?? NOTHING,
      whose: whoseProject(p, orgs, me),
      main: leads(p) || placed.includes(p.id),
    };
  });
  const main = rows.filter((r) => r.main);
  const first = new Set(main.slice(0, main.length > FIRST + 2 ? FIRST : main.length));
  // The one the viewer is in and any with an alert or a preview waiting always show, in their own places.
  const shown = rows.filter((r) => (open ? all || first.has(r) || r.waits.alerts.length > 0 || r.waits.previews > 0 || (held.list === list && held.ids.includes(r.project.id)) : false) || r.inside);
  const hidden = rows.filter((r) => !shown.includes(r));

  const place = (ids: string[], id: string) => {
    setHeld({ list, ids });
    const keep = new Set([id, ...rows.filter((r) => r.main).map((r) => r.project.id)]);
    arrange(list, placedAfter(ids, rows.map((r) => r.project.id), (x) => keep.has(x)));
  };
  const reorder = useReorder(place);

  if (!open && !shown.length) return null;
  return (
      <div className="fade-in flex flex-col gap-px">
        {open && ws.status === "error" ? (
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
        {open && ws.status === "loading" && <ProjectRowsSkeleton />}
        {open && ws.live === "paused" && (
          <p className="px-2 text-[11px] text-subtle">
            Live updates paused.{" "}
            <button type="button" onClick={() => liveFeed.retry()} className="text-muted underline-offset-2 hover:text-fg hover:underline">
              Retry
            </button>
          </p>
        )}
        {open && ws.status === "ready" && !main.length && (
          <button
            onClick={openNewProject}
            className="rounded-lg border border-dashed border-line-2 px-2 py-2 text-left text-[12px] text-muted transition-colors hover:border-line-3 hover:text-fg"
          >
            {ws.projects.length ? "No projects here yet. Make one" : "Make your first project"}
          </button>
        )}
        <ul {...reorder.list} className="flex flex-col gap-0.5">
          {shown.map((r) => (
            <li key={r.project.id} data-row={r.project.id} className={`group/row relative ${ws.fresh?.has(r.project.id) ? "rise" : ""}`}>
              <ProjectItem
                {...r}
                current={pathname === r.base}
                org={orgs.orgs.find((o) => o.id === r.project.owner)}
                onTop={rows[0] === r ? undefined : () => place([r.project.id, ...shown.filter((x) => x !== r).map((x) => x.project.id)], r.project.id)}
                onReset={placed.length ? () => arrange(list, null) : undefined}
              />
            </li>
          ))}
        </ul>
        {reorder.status}
        {open && (hidden.length > 0 || (all && rows.length > first.size)) && (
          <div className="flex items-center">
          <button
            type="button"
            onClick={() => setAll((a) => !a)}
            aria-expanded={all}
            className="flex h-8 min-w-0 flex-1 items-center gap-2.5 rounded-lg px-2 text-[12.5px] text-subtle transition-colors hover:text-fg"
          >
            <Slot>
              <ChevronDown className={`size-3.5 transition-transform duration-200 motion-reduce:transition-none ${all ? "rotate-180" : ""}`} />
            </Slot>
            {all ? "Show fewer" : `${hidden.length} more`}
            <Owners of={hidden.flatMap((r) => r.whose ?? [])} />
          </button>
          {all && orgs.scope === "personal" && kept.status === "ready" && orgs.orgs.length > 0 && (
            <button
              type="button"
              onClick={(e) => setPicking(e.currentTarget)}
              aria-label="Choose what shows here"
              aria-haspopup="menu"
              title="Choose what shows here"
              className="mr-2 grid size-5 shrink-0 place-items-center rounded-md text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg"
            >
              <SlidersHorizontal className="size-3.5" />
            </button>
          )}
          </div>
        )}
        {picking && (
          <Suspense fallback={null}>
            <OwnViewMenu at={picking} orgs={orgs.orgs} projects={ws.projects} list={kept.list} onClose={() => setPicking(null)} />
          </Suspense>
        )}
      </div>
  );
}

/** Whose projects wait behind "N more", as their pictures: three at most, each once. */
function Owners({ of }: { of: Whose[] }) {
  const each = [...new Map(of.map((w) => [`${w.kind}:${w.name}`, w])).values()].slice(0, 3);
  if (!each.length) return null;
  return (
    <span className="ml-auto flex gap-1" title={each.map((w) => w.label).join(", ")}>
      {each.map((w) => (
        <OwnerMark key={`${w.kind}:${w.name}`} whose={w} size={14} />
      ))}
    </span>
  );
}

/**
 * A project's row, the height of a bot's: its icon at a face's size, its name, and what's up with
 * it. One that isn't the context's own wears its owner's picture on the icon's corner, with who
 * that is faintly under the name.
 */
function ProjectItem({ project: p, base, inside, current, waits, whose, org, onTop, onReset }: { project: WorkspaceProject; base: string; inside: boolean; current: boolean; waits: Waiting; whose: Whose | null; org?: Org; onTop?: () => void; onReset?: () => void }) {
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
          <ProjectRowMenu project={p} at={menu === "button" ? more.current : menu} org={org} onTop={onTop} onReset={onReset} onClose={() => setMenu(null)} />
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

const PROJECT_ROW = "flex h-9 items-center gap-2.5 rounded-lg px-2 text-[13px]";

/** The project rows' places while the workspace loads. */
function ProjectRowsSkeleton() {
  return (
    <div aria-hidden className="skeleton-in flex flex-col gap-px">
      {[52, 36].map((w) => (
        <div key={w} className={PROJECT_ROW}>
          <Skeleton className="mx-px size-6 shrink-0 rounded-md" />
          <Skeleton className="h-2.5" style={{ width: `${w}%` }} />
        </div>
      ))}
    </div>
  );
}

/**
 * What a project's row says at its end, only when there's something: its open alerts nobody
 * acknowledged, else how many of its agents work, else the previews that need someone, else what's
 * staged. Its own component: the agents' state changes with every event they send, and only this
 * shows it, not the whole list.
 */
function ProjectState({ project, staged, waits }: { project: WorkspaceProject; staged: number; waits: Waiting }) {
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
