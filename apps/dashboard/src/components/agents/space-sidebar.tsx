/**
 * The dashboard's sidebar while the space is open (docs/code/agents-design.md, "The space"): its pages, its
 * machines and threads, and its tools, in place of everywhere else to go. The rows are here, so they
 * stand from the first frame; the lists in the middle are the page's (`space-lists.tsx`), which has the live client.
 */
import { Activity, ArrowLeft, BellDot, KeyRound, LayoutGrid, Plug, Server, Settings, Share2, Zap, type LucideIcon } from "lucide-react";
import { useLocation } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { Link } from "@/components/link";
import { agentsHref, isPage, setAgentsView, SPACE, useAgentsSurface, viewFromPath, type AgentsView } from "@/lib/agents-surface";
import { spaceSlot, useSpace } from "@/lib/agents-space";
import { SidebarBots } from "../bots/sidebar-bots";
import { Skeleton } from "../loading";
import { SectionHead, useFolded } from "../workspace/side-section";
import { navRow, SideScroll, Slot } from "../workspace/side-slide";
import { Sidebar } from "../workspace/sidebar";
import { openGatewayMe } from "./gateway/popup-state";
import { openSettings } from "./provider-setup";

export const SpaceSidebar = () => <Sidebar inside={<SpacePlaces />} />;

/** A window this tall has room for the tools under the threads from the start. */
const TALL = 1000;

const plain = (e: React.MouseEvent) => e.button === 0 && !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey;

function SpacePlaces() {
  // From the address, which the server knows too; the page behind an open conversation is the store's.
  const pathname = useLocation({ select: (l) => l.pathname });
  const behind = useAgentsSurface().page;
  const view = viewFromPath(pathname) ?? behind;
  const page = isPage(view) ? view : behind;
  const space = useSpace();
  const [tools, toggleTools] = useFolded("space-tools", TALL);
  // Beside a conversation or settings, the page behind them is still where they are.
  const at = view.kind === "automations" || (view.kind === "settings" && view.target === "owner") ? null : page.kind;
  return (
    <>
      <SideScroll keep="space">
        <Link href="/dashboard" data-goes="" aria-label="Back to Home" title="Back to Home (Esc)" className={`${navRow(false)} shrink-0 font-medium`}>
          <Slot>
            <ArrowLeft className="size-4" />
          </Slot>
          Home
        </Link>
        <nav aria-label={SPACE} className="mt-4 flex shrink-0 flex-col gap-0.5">
          <Row icon={LayoutGrid} to={{ kind: "canvas" }} here={at === "canvas"}>Everything</Row>
          <Row icon={BellDot} to={{ kind: "needs" }} here={at === "needs"} count={space.needs} loud says="waiting for you">Needs you</Row>
          <Row icon={Activity} to={{ kind: "running" }} here={at === "running"} count={space.running} says="running">Running</Row>
          <Row icon={Server} to={{ kind: "machines" }} here={at === "machines" && !(page.kind === "machines" && page.machine)} count={space.machines} says="machines">Machines</Row>
          <Row icon={Zap} to={{ kind: "automations", ...(space.notices ? { list: "notices" as const } : {}) }} here={view.kind === "automations"} count={space.notices} loud says="new notices">Automations</Row>
        </nav>
        <div className="mt-4 pb-4 empty:hidden">
          <SidebarBots />
        </div>
        <div ref={spaceSlot} data-space-lists>
          {space.machines === undefined && <ListsSkeleton />}
        </div>
      </SideScroll>
      <nav aria-label="Tools" className="flex shrink-0 flex-col gap-0.5 pb-1">
        <SectionHead title="Tools" open={tools} onToggle={toggleTools} >
          {!tools && (
            <button type="button" data-goes="" onClick={() => setAgentsView({ kind: "settings", target: "owner" })} aria-label="Settings" title="Settings (⌘,)" className="mr-2 grid size-5 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg">
              <Settings className="size-3.5" />
            </button>
          )}
        </SectionHead>
        {tools && (
          <>
        <Row icon={KeyRound} go={() => openGatewayMe()} popup>Model access</Row>
        <Row icon={Plug} go={() => openSettings("owner", "Integrations")}>Integrations</Row>
        <Row icon={Share2} go={() => openSettings("owner", "Shared links")}>Shared links</Row>
        <Row icon={Settings} to={{ kind: "settings", target: "owner" }} here={view.kind === "settings" && view.target === "owner"}>Settings</Row>
          </>
        )}
      </nav>
    </>
  );
}

/** One place (`to`: a page of its own, so it opens in a tab too) or one thing to open (`go`). */
function Row({ icon: Icon, to, go, here = false, count, loud, says, popup, children }: { icon: LucideIcon; to?: AgentsView; go?: () => void; here?: boolean; count?: number; loud?: boolean; says?: string; popup?: boolean; children: string }) {
  const search = useLocation({ select: (l) => l.searchStr ?? "" });
  const body: ReactNode = (
    <>
      <Slot>
        <Icon className="size-4" />
      </Slot>
      <span className="truncate">{children}</span>
      {!!count && (
        <span className={`ml-auto font-mono text-[11px] tabular-nums ${loud ? "text-accent" : "text-muted"}`} aria-label={`${count} ${says}`}>
          {count > 99 ? "99+" : count}
        </span>
      )}
    </>
  );
  if (!to)
    return (
      <button type="button" data-goes="" onClick={go} aria-haspopup={popup ? "dialog" : undefined} className={`${navRow(false)} w-full text-left`}>
        {body}
      </button>
    );
  return (
    <Link
      href={agentsHref(to, search)}
      data-goes=""
      aria-current={here ? "page" : undefined}
      onClick={(e) => {
        if (!plain(e)) return;
        e.preventDefault();
        setAgentsView(to);
      }}
      className={navRow(here)}
    >
      {body}
    </Link>
  );
}

function ListsSkeleton() {
  return (
    <div aria-hidden className="skeleton-in flex flex-col gap-px pt-7">
      {[58, 44, 66].map((w) => (
        <div key={w} className="flex h-8 items-center gap-2.5 px-2">
          <Skeleton className="mx-px size-5 shrink-0 rounded-md" />
          <Skeleton className="h-2.5" style={{ width: `${w}%` }} />
        </div>
      ))}
    </div>
  );
}
