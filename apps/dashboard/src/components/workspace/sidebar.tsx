import { Container, House, Inbox, Plus, Search } from "lucide-react";
import { useLocation } from "@tanstack/react-router";
import { useState, type ReactNode } from "react";
import { Link } from "@/components/link";
import { arrange, inOrder, useArranged } from "@/lib/arrange";
import { requestSignIn } from "@/lib/code-token";
import { SPACE, viewFromPath } from "@/lib/agents-surface";
import { ownOn, rowAt, rowsOf, useSpaceUnread } from "@/lib/on-space";
import { dropOn, pageFor, useDeskAway } from "@/lib/desk-switch";
import { NEW, scopesOfProject, useDesk, useDesks, useSpace, type DeskPage } from "@/lib/desks";
import { liveFeed, loadWorkspace, useWorkspace } from "@/lib/workspace-store";
import { useOrgs } from "@/lib/org-scope";
import { NOTHING, useNeedsYou } from "@/lib/home-waiting";
import { useProjectList } from "@/lib/project-list";
import { useContextBilling } from "@/lib/billing-summary";
import { Skeleton } from "../loading";
import { DeskEnds, DeskMarks, DeskName, DeskPager, SideAsLeft } from "../desks/sidebar-desks";
import { ShowsOf } from "../desks/showing";
import { inAgentsWindow, placeHref, Whose } from "../desks/whose";
import { useMyHandle } from "../desks/desk-icon";
import { MarkLogo } from "../mark-state";
import { openPalette } from "../palette";
import { AccountMenu } from "./account";
import { ActiveElevations, ElevationOfferNote } from "./elevation-notes";
import { liveThreads, useAgents } from "./agents";
import { openNewProject } from "./new-project-open";
import { ProjectItem, resourceAt } from "./project-row";
import { SidebarBots } from "../bots/sidebar-bots";
import { useReorder } from "./reorder";
import { SidebarShortcuts } from "./shortcuts";
import { navRow, SideScroll, Slide, Slot } from "./side-slide";
import { Grip, SectionHead, useFolded } from "./side-section";

const SECTIONS = ["bots", "projects"] as const;

/**
 * The dashboard's sidebar, as little as it can be: three places to go, the bots by name, the
 * projects, and who's signed in. It holds the current desk's (docs/desks.md), with the other desks'
 * beside it: a swipe goes to the next, and the marks at the foot say which one it is. Once something is opened its middle slides over to that thing's own
 * places, with the way back over them. Search is the icon at the top (⌘K); the month's
 * spend is on Home and in the account's menu, and here only when it stopped something.
 */
export function Sidebar({ inside = null, slim = false }: { /** What's opened, whose places it holds instead (side-places.tsx). */ inside?: ReactNode; /** Beside a public page, where it can show only its icons (sheet/side.tsx): search has a row, and there's no swiping. */ slim?: boolean }) {
  const place = useLocation({ select: (l) => l.pathname + (l.searchStr ?? "") });
  const { current } = useDesks();
  const away = useDeskAway();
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
        <DeskName />
        <button
          type="button"
          onClick={(e) => openPalette(e.currentTarget)}
          aria-label="Search or ask"
          title="Search or ask (⌘K)"
          className="grid size-7 shrink-0 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.05] hover:text-fg"
        >
          <Search className="size-4" />
        </button>
      </div>

      <DeskMarks top />
      {slim ? (
        <Slide inside={inside}>
          <Middle place={place} slim />
        </Slide>
      ) : (
        <DeskPager>
          {(desk) => {
            const here = desk.id === current && !away;
            return (
              <Slide inside={here ? inside : null} keeps={here}>
                {here ? (
                  <Middle place={place} />
                ) : (
                  // It stands on the page it opens on, with what's opened there.
                  <SideAsLeft id={desk.id}>
                    <Middle place={pageFor(desk.id)} />
                  </SideAsLeft>
                )}
              </Slide>
            );
          }}
        </DeskPager>
      )}
      <DeskMarks />

      <div data-wide className="shrink-0">
        <BillingTrouble />
        <ElevationOfferNote />
        <ActiveElevations />
      </div>
      <AccountMenu />
    </div>
  );
}

/** One desk's middle: where to go, and its bots and projects. */
function Middle({ place, slim = false }: { place: string; slim?: boolean }) {
  const pathname = place.split("?")[0];
  const desk = useDesk();
  const sections = inOrder(SECTIONS, useArranged("sections"), (x) => x);
  const reorder = useReorder((ids) => arrange("sections", ids));
  const [home, inbox, agents] = [pathname === "/dashboard" || pathname === "/dashboard/explore", pathname === "/dashboard/inbox", viewFromPath(pathname) !== null];
  return (
    <>
      <SideScroll keep={`home:${desk.id}`}>
        <nav aria-label="Main" className="flex shrink-0 flex-col gap-0.5">
          <Place page="home" at={place} on={home}>
            {(href) => (
              <SideLink href={href} icon={<House className="size-4" />} active={home}>
                Home
              </SideLink>
            )}
          </Place>
          {slim && (
            <button type="button" onClick={(e) => openPalette(e.currentTarget)} aria-label="Search or ask" className={`sheet-search w-full text-left ${navRow(false).replace("flex ", "")}`}>
              <Slot>
                <Search className="size-4" />
              </Slot>
              Search
              <kbd className="ml-auto font-mono text-[11px] text-subtle">⌘K</kbd>
            </button>
          )}
          <Place page="inbox" at={place} on={inbox}>
            {(href) => <InboxLink href={href} active={inbox} />}
          </Place>
          <Place page="agents" at={place} on={agents}>
            {(href) => <AgentsLink href={href} open={agents} />}
          </Place>
        </nav>
        {/* Its two sections, in the order the viewer drags them into. */}
        <div {...reorder.list} data-sections className="mt-6 flex flex-col gap-5">
          {sections.map((id) => (
            <div key={id} data-row={id} className="empty:hidden">
              {id === "bots" ? <SidebarBots /> : <Projects pathname={pathname} />}
            </div>
          ))}
        </div>
        <DeskEnds />
      </SideScroll>
      {reorder.status}
    </>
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

/** A place to go: all of its row goes there, and at its end is whose it is, or all whose the space shows (`Whose`). `at`: the page that's open. */
function Place({ page, at, on: active, children }: { page: DeskPage; at: string; on: boolean; children: (href: string) => ReactNode }) {
  const desk = useSpace();
  const orgs = useOrgs();
  const me = useMyHandle();
  const search = useLocation({ select: (l) => l.searchStr ?? "" });
  const rows = rowsOf(desk, page, orgs);
  const asks = new URLSearchParams(at.split("?")[1]);
  // Workspaces' addresses name the owner, by name.
  const named = asks.get("owner");
  const org = orgs.orgs.find((o) => o.name === named)?.id;
  const open = rowAt(rows, page !== "agents" ? asks.get("of") : !named ? undefined : ownOn(desk, page, orgs) === (org ?? "personal") ? "own" : (org ?? "personal"));
  return (
    <div data-place={page} className={`${navRow(active)} group/place relative pr-1`}>
      {/* It says how many wait in the one that's open, and goes to the first. */}
      <ShowsOf page={page} of={active ? open : rows[0]}>
        {children(placeHref(desk, page, orgs, rows[0], me, rows, search))}
      </ShowsOf>
      <Whose desk={desk} page={page} open={open} active={active} />
    </div>
  );
}
const PLACE_LINK = "flex h-full min-w-0 flex-1 items-center gap-2.5 after:absolute after:inset-0 after:rounded-lg";
/** Which one is open is the whole address's to say: the router counts any that starts the same. */
const EXACT = { exact: true };

function SideLink({ href, icon, active, children }: { href: string; icon: ReactNode; active: boolean; children: ReactNode }) {
  return (
    <Link href={href} activeOptions={EXACT} aria-current={active ? "page" : undefined} className={PLACE_LINK}>
      <Slot>{icon}</Slot>
      {children}
    </Link>
  );
}

/** The inbox's row in the nav, with how many of the space's rows are unread. */
function InboxLink({ href, active }: { href: string; active: boolean }) {
  const unread = useSpaceUnread()?.here ?? 0;
  return (
    <SideLink href={href} icon={<Inbox className="size-4" />} active={active}>
      Inbox
      {unread > 0 && (
        <span className="ml-auto font-mono text-[11px] text-muted tabular-nums" aria-label={`${unread} unread`}>
          {unread > 99 ? "99+" : unread}
        </span>
      )}
    </SideLink>
  );
}

/** The space where agents work: its row opens the canvas (⌘J), with how many wait for the viewer. It stays current on every page there. */
function AgentsLink({ href, open }: { href: string; open: boolean }) {
  const data = useAgents();
  const waiting = data ? liveThreads(data).filter((t) => t.status === "waiting").length : 0;
  return (
    <Link href={href} activeOptions={EXACT} onClick={(e) => new URL(href, location.href).searchParams.has("owner") || inAgentsWindow(e)} aria-current={open ? "page" : undefined} title="Agents and sandboxes (⌘J)" className={PLACE_LINK}>
      <Slot>
        <Container className="size-4" />
      </Slot>
      {SPACE}
      {waiting > 0 && (
        <span className="ml-auto font-mono text-[11px] text-accent tabular-nums" aria-label={`${waiting} waiting for you`}>
          {waiting}
        </span>
      )}
    </Link>
  );
}

/**
 * The desk's projects, all of them, under a heading that folds them away: folded, a dot says one of them
 * has an alert or a preview waiting, and the project they're in still shows, so the sidebar always
 * says where they are.
 */
function Projects({ pathname }: { pathname: string }) {
  const [open, toggle] = useFolded("projects");
  const ws = useWorkspace();
  const needs = useNeedsYou();
  const waits = useProjectList().projects.map((p) => needs.get(p.project.id) ?? NOTHING);
  const alerts = waits.some((w) => w.alerts.length > 0);
  return (
    <section aria-label="Projects">
      <SectionHead
        title="Projects"
        open={open}
        onToggle={toggle}
        mark={(alerts || waits.some((w) => w.previews > 0)) && <i role="img" aria-label={alerts ? "An alert is open" : "A preview needs you"} className={`size-1.5 rounded-full ${alerts ? "bg-danger" : "bg-accent"}`} />}
      >
        <button onClick={openNewProject} aria-label="New project" title="New project" className="mr-2 grid size-5 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg">
          <Plus className="size-3.5" />
        </button>
      </SectionHead>
      <div className="flex flex-col gap-4">
        <ProjectRows pathname={pathname} open={open} />
        {open && <SidebarShortcuts pathname={pathname} />}
      </div>
    </section>
  );
}

/** Every project on the desk (`useProjectList`), each dragged where they want it (`useReorder`). */
function ProjectRows({ pathname, open }: { pathname: string; open: boolean }) {
  const stream = useLocation({ select: (l) => (l.search as { stream?: unknown }).stream });
  const here = resourceAt(pathname, typeof stream === "string" ? stream : undefined);
  const ws = useWorkspace();
  const needs = useNeedsYou();
  const desk = useDesk();
  const { list, placed, projects } = useProjectList();
  const rows = projects.map(({ project: p, whose }) => {
    const base = `/dashboard/projects/${p.id}`;
    return {
      project: p,
      base,
      // Its own pages, or the page of a resource it holds (a Redis database, a bucket, a service).
      inside: pathname === base || pathname.startsWith(`${base}/`) || (!!here && p.resources.some((r) => r.kind === here.kind && r.ref === here.ref)),
      waits: needs.get(p.id) ?? NOTHING,
      whose,
    };
  });
  const shown = open ? rows : rows.filter((r) => r.inside);
  // They come in once they're read. Every page draws a sidebar of its own, and in the next one they're simply there.
  const [came] = useState(ws.status !== "ready");
  const orgs = useOrgs();
  const reorder = useReorder((ids) => arrange(list, ids), (id, to) => {
    const p = ws.projects.find((x) => x.id === id);
    if (p) dropOn(to, "projects", id, scopesOfProject(p, orgs), p.name);
  });

  if (!open && !shown.length) return null;
  return (
      <div className={`flex flex-col gap-px ${came ? "fade-in" : ""}`}>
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
        {open && ws.status === "ready" && !rows.length && (desk.id === NEW || ws.projects.length > 0) && <p className="px-2 py-1 text-[12px] text-subtle">{desk.id === NEW ? "None picked yet" : "None in this space"}</p>}
        {open && ws.status === "ready" && !ws.projects.length && desk.id !== NEW && (
          <button
            data-wide
            onClick={openNewProject}
            className="rounded-lg border border-dashed border-line-2 px-2 py-2 text-left text-[12px] text-muted transition-colors hover:border-line-3 hover:text-fg"
          >
            Make your first project
          </button>
        )}
        <ul {...reorder.list} className="flex flex-col gap-0.5">
          {shown.map((r) => (
            <li key={r.project.id} data-row={r.project.id} className={`group/row relative ${ws.fresh?.has(r.project.id) ? "rise" : ""}`}>
              <Grip className="inset-y-0 group-hover/row:opacity-100" />
              <ProjectItem
                {...r}
                current={pathname === r.base}
                onTop={rows[0] === r ? undefined : () => arrange(list, [r.project.id, ...rows.filter((x) => x !== r).map((x) => x.project.id)])}
                onReset={placed ? () => arrange(list, null) : undefined}
              />
            </li>
          ))}
        </ul>
        {reorder.status}
      </div>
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
