import { ChevronsUpDown, Layers } from "lucide-react";
import { Suspense, useState, type MouseEvent } from "react";
import { Link } from "@/components/link";
import { agentsHref } from "@/lib/agents-surface";
import { openAgentsWindow } from "@/lib/desktop";
import { auto, type Desk, type DeskPage, type Of } from "@/lib/desks";
import { ownOn, pickable, rowHref, rowsOf, useSpaceUnread } from "@/lib/on-space";
import { useOrgs, type OrgsState } from "@/lib/org-scope";
import { onDemand } from "../on-demand";
import { liveThreads, useAgents } from "../workspace/agents";
import { DeskIcon, useMyHandle } from "./desk-icon";
import { ShowsOf } from "./showing";

const WhoseMenu = onDemand(() => import("./whose-menu").then((m) => m.WhoseMenu));

export const PAGE_NAMES: Record<DeskPage, string> = { home: "Home", inbox: "Inbox", agents: "Workspaces" };

/** Whose a page is, as small as the marks of the spaces. */
export function OfIcon({ desk, page, of, size = 14 }: { desk: Desk; page: DeskPage; of: Of; size?: number }) {
  const orgs = useOrgs();
  const whose = of === "own" ? ownOn(desk, page, orgs) : of;
  if (whose === "all") return <Layers aria-hidden className="shrink-0" style={{ width: size, height: size }} />;
  return <DeskIcon desk={whose ? auto(whose) : desk} size={size} />;
}

/** Where a page of somebody's is, among those a desk has. */
export function placeHref(desk: Desk, page: DeskPage, orgs: OrgsState, of: Of, me: string, rows = rowsOf(desk, page, orgs), search = ""): string {
  if (page !== "agents") return rowHref(page, rows, of);
  const whose = of === "own" ? ownOn(desk, page, orgs) : of;
  return agentsHref({ kind: "canvas" }, search, whose === "personal" ? (of === rows[0] ? undefined : me) : orgs.orgs.find((o) => o.id === whose)?.name);
}

/** The person's own agents open in the desktop app's window for them. */
export const inAgentsWindow = (e: MouseEvent) => {
  if (e.button === 0 && !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey && openAgentsWindow({ kind: "canvas" })) e.preventDefault();
};

const press = "outline-none focus-visible:ring-2 focus-visible:ring-accent/60 focus-visible:ring-inset";

/**
 * At the end of a page's row in the sidebar, whose it is: the one owner's name, or a mark for each where the space shows
 * several, the open one with its name. A mark goes to that owner's; the open one, or the arrows, choose
 * whose there are. Nothing for somebody in no organisation, whose everything is their own.
 */
export function Whose({ desk, page, open, active }: { desk: Desk; page: DeskPage; /** Whose is open, where the page is (`active`). */ open: Of; active: boolean }) {
  const orgs = useOrgs();
  const me = useMyHandle();
  const [row, choose] = useState<Element | null>(null);
  if (!orgs.orgs.length) return null;
  const picks = pickable(desk, page, orgs);
  const rows = rowsOf(desk, page, orgs);
  const name = (of: Of) => picks.find((p) => p.of === of)?.name ?? "This space";
  const change = (e: MouseEvent) => {
    e.preventDefault();
    choose(e.currentTarget.closest("[data-place]"));
  };
  const several = rows.length > 1;
  const arrows = <ChevronsUpDown aria-hidden className="size-3.5 shrink-0 opacity-0 transition-opacity duration-150 group-hover/place:opacity-100 group-has-aria-expanded/place:opacity-100 group-focus-visible/whose:opacity-100 pointer-coarse:opacity-70" />;
  return (
    <span className="relative flex shrink-0 items-center gap-px">
      {several &&
        rows.map((of) => {
          const on = active && of === open;
          return (
            <Link
              key={of}
              href={placeHref(desk, page, orgs, of, me, rows)}
              activeOptions={{ exact: true }}
              aria-current={on ? "page" : undefined}
              aria-label={`${PAGE_NAMES[page]}, ${name(of)}`}
              title={`${PAGE_NAMES[page]}, ${name(of)}`}
              onPointerEnter={on ? WhoseMenu.warm : undefined}
              onClick={(e) => (on ? change(e) : page === "agents" && of === rows[0] && name(of) === "Personal" ? inAgentsWindow(e) : undefined)}
              className={`fade-in relative flex h-[22px] items-center rounded-[7px] px-[3px] text-[11.5px] transition-colors duration-150 ${press} ${on ? "bg-fg/[0.09] text-fg inset-shadow-highlight" : "text-subtle hover:bg-fg/[0.07] hover:text-fg"}`}
            >
              <OfIcon desk={desk} page={page} of={of} />
              {/* It opens to its name as they come to it. Workspaces' own name leaves room for two. */}
              {rows.length <= (page === "agents" ? 2 : 3) && (
                <span className={`grid transition-[grid-template-columns,opacity] duration-200 ease-out motion-reduce:transition-none ${on ? "grid-cols-[1fr]" : "grid-cols-[0fr] opacity-0"}`}>
                  <span className="min-w-0 overflow-hidden">
                    <span className="block max-w-[60px] truncate pr-0.5 pl-1">{name(of)}</span>
                  </span>
                </span>
              )}
              {/* The row's number is the open one's, or the first's. */}
              {page !== "home" && of !== "all" && of !== (active ? open : rows[0]) && (
                <ShowsOf page={page} of={of}>
                  {page === "inbox" ? <Unread /> : <Asking />}
                </ShowsOf>
              )}
            </Link>
          );
        })}
      <button
        type="button"
        onPointerEnter={WhoseMenu.warm}
        onClick={change}
        aria-haspopup="menu"
        aria-expanded={row ? true : undefined}
        aria-label={`${PAGE_NAMES[page]} shows ${rows.map(name).join(", ")}. Change it`}
        title={`Choose whose ${PAGE_NAMES[page]} this space shows`}
        className={`group/whose flex h-6 max-w-[96px] items-center gap-1 rounded-md text-[11.5px] text-subtle transition-colors duration-150 hover:bg-fg/[0.07] hover:text-fg ${press} ${several ? "-mr-1" : "px-1"}`}
      >
        {!several && <span className={`min-w-0 truncate ${rows[0] === "own" ? "" : "text-soft"}`}>{name(rows[0])}</span>}
        {arrows}
      </button>
      {row && (
        <Suspense fallback={null}>
          <WhoseMenu desk={desk} page={page} at={row} open={active ? open : undefined} onClose={() => choose(null)} />
        </Suspense>
      )}
    </span>
  );
}

const Unread = () => ((useSpaceUnread()?.here ?? 0) > 0 ? <Dot>unread</Dot> : null);
function Asking() {
  const data = useAgents();
  return data && liveThreads(data).some((t) => t.status === "waiting") ? <Dot>waiting for you</Dot> : null;
}
const Dot = ({ children }: { children: string }) => <i title={children} className="absolute top-0.5 right-0.5 size-1.5 rounded-full bg-accent" />;
