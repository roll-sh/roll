import { Check, Compass, Container, House, Inbox, LayoutGrid, Link2, LucideProvider, Menu, X } from "lucide-react";
import { useLocation, useRouter } from "@tanstack/react-router";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { PhoneNav } from "@/components/app-shell";
import { NewBotHost } from "@/components/bots/new-bot-open";
import { NavProgress } from "@/components/loading";
import { PaletteHost } from "@/components/palette";
import { ReauthDialog } from "@/components/reauth-dialog";
import { PAGE } from "@/components/repo/public-header";
import { InShell } from "@/components/shell-context";
import { DesksOverviewHost } from "@/components/desks/overview-open";
import { OrgSheetHost } from "@/components/orgs/org-sheet-open";
import { NewProjectHost } from "@/components/workspace/new-project-open";
import { ProjectIcon } from "@/components/workspace/project-icon";
import { Sidebar } from "@/components/workspace/sidebar";
import { PanelLinks, ROOM, useDocked, useHostsPanel } from "@/lib/bots-panel";
import { copyPlain } from "@/lib/copy-plain";
import { cameFrom, historyIndex, type From } from "@/lib/sheet-state";
import { useWorkspace } from "@/lib/workspace-store";
import { Side } from "./side";
import "./sheet.css";

const QUIET = "flex h-7 shrink-0 items-center gap-1.5 rounded-lg px-2 text-[12.5px] text-muted outline-none transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/60";

const HOME = { name: "Home", href: "/dashboard" };

/** Escape is for what's open over the page first, and for a field being typed in. */
const busy = (e: KeyboardEvent) =>
  e.defaultPrevented ||
  !!(e.target as HTMLElement | null)?.closest?.("input, textarea, select, [contenteditable=true], [role=dialog], [role=menu]") ||
  !!document.querySelector("[aria-modal=true], [role=menu]:not([inert] *):not([inert]), aside[data-open]");

/**
 * A public page for someone signed in: the same page at the same address, as a sheet on the
 * dashboard page they opened it from, whose top shows above it and is the way back.
 */
export function PublicSheet({ back, repo, crumb, search, tabs, flush, children }: { /** The dashboard's own page of it, for whoever came straight here. */ back?: { name: string; href: string } | null; repo: boolean; crumb?: ReactNode; search?: ReactNode; tabs?: ReactNode; flush: boolean; children: ReactNode }) {
  useHostsPanel(true);
  const router = useRouter();
  const pathname = useLocation({ select: (l) => l.pathname });
  const docked = useDocked(pathname);
  const [from, setFrom] = useState<From | null>(null);
  const [drawer, setDrawer] = useState(false);
  const [copied, setCopied] = useState(false);
  useEffect(() => setFrom(cameFrom()), []);
  const under = from ?? back ?? HOME;
  const straight = (back ?? HOME).href;
  useEffect(() => setDrawer(false), [pathname]);

  // Back to the page itself, scrolled as it was, however many pages were read on the sheet.
  // Once: a second Escape while it leaves would go a page further back.
  const leaving = useRef(false);
  const close = useCallback(() => {
    if (leaving.current) return;
    leaving.current = true;
    setTimeout(() => (leaving.current = false), 1000);
    const to = cameFrom();
    const steps = to ? historyIndex() - to.index : 0;
    if (steps > 0) router.history.go(-steps);
    else void router.navigate({ href: to?.href ?? straight });
  }, [router, straight]);
  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !busy(e)) close();
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [close]);

  const copy = () => {
    void copyPlain(location.href).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    });
  };
  // An owner's tabs fit beside its name, as Home's do; a repository's need a row.
  const beside = !repo && !!tabs;
  return (
    <InShell.Provider value={true}>
      <LucideProvider strokeWidth={1.5}>
        <PanelLinks.Provider value={true}>
          <div data-agents data-shell className="flex min-h-svh w-full">
            <a href="#main" className="sr-only rounded-md bg-panel px-3 py-1.5 text-[12.5px] text-fg focus:not-sr-only focus:fixed focus:top-2 focus:left-2 focus:z-50">
              Skip to content
            </a>
            <Side>
              <Sidebar slim />
            </Side>
            <div className="sheet-page relative flex min-w-0 flex-1 flex-col md:py-2 md:pr-2">
              <button type="button" onClick={close} className="sheet-under max-md:hidden print:hidden" aria-label={`Back to ${under.name}`}>
                <span>
                  <PlaceIcon href={under.href} /> {under.name}
                </span>
                <span>Back</span>
              </button>
              <div data-repo-page={repo ? "inside" : undefined} data-tight={docked || undefined} className="sheet-panel relative flex min-w-0 flex-1 flex-col md:rounded-xl md:border md:border-line-2 md:inset-shadow-highlight">
                <header className="sticky top-0 z-20 border-b border-line bg-canvas/85 backdrop-blur md:rounded-t-xl print:static">
                  <div data-titlebar="page" className={`${PAGE} flex h-12 items-center gap-2.5`}>
                    <button type="button" onClick={() => setDrawer(true)} aria-label="Menu" className="grid size-7 shrink-0 place-items-center rounded-md text-muted hover:text-fg md:hidden">
                      <Menu className="size-4" />
                    </button>
                    <nav aria-label="Breadcrumb" className="flex min-w-0 shrink-0 items-center gap-2 text-[14px]">
                      {crumb}
                    </nav>
                    {beside && <div className="sheet-beside @container/bar ml-4 flex h-12 min-w-0 flex-1 items-end max-lg:hidden">{tabs}</div>}
                    <div className="ml-auto flex shrink-0 items-center gap-1 print:hidden">
                      {repo && search}
                      <button type="button" onClick={copy} className={`${QUIET} max-sm:hidden`}>
                        {copied ? <Check className="size-3.5" /> : <Link2 className="size-3.5" />} {copied ? "Copied" : "Copy link"}
                      </button>
                      <button type="button" onClick={close} aria-label="Close" title={`Back to ${under.name} (Esc)`} className={`${QUIET} -mr-1.5 w-7 justify-center px-0`}>
                        <X className="size-4" />
                      </button>
                    </div>
                  </div>
                  {tabs && <div className={`${PAGE} sheet-tabs @container/bar h-11 flex items-end gap-4 print:hidden ${beside ? "lg:hidden" : ""}`}>{tabs}</div>}
                  <NavProgress />
                </header>
                <div
                  id="main"
                  tabIndex={-1}
                  className={`flex min-w-0 flex-1 flex-col outline-none ${flush ? "" : "pb-16"} ${tabs ? "[--public-top:5.75rem]" : "[--public-top:3rem]"} ${beside ? "lg:[--public-top:3rem]" : ""}`}
                >
                  {children}
                </div>
              </div>
            </div>
            <div aria-hidden className="hidden shrink-0 transition-[width] duration-[var(--teammate-slide,260ms)] ease-drawer motion-reduce:transition-none min-[1400px]:block" style={{ width: docked ? ROOM : 0 }} />
            {drawer && (
              <PhoneNav onClose={() => setDrawer(false)}>
                <Sidebar />
              </PhoneNav>
            )}
            <NewProjectHost />
            <OrgSheetHost />
            <DesksOverviewHost />
            <NewBotHost />
            <ReauthDialog />
            <PaletteHost />
          </div>
        </PanelLinks.Provider>
      </LucideProvider>
    </InShell.Provider>
  );
}

/** The dashboard page's own mark: a project's icon, or its place's. */
function PlaceIcon({ href }: { href: string }) {
  const ws = useWorkspace();
  const path = href.split(/[?#]/)[0];
  const id = /^\/dashboard\/projects\/([^/]+)/.exec(path)?.[1];
  const project = id && ws.projects.find((p) => p.id === decodeURIComponent(id));
  if (project) return <ProjectIcon project={project} className="size-5" />;
  const Icon = path === "/dashboard" ? House : path === "/dashboard/explore" ? Compass : path === "/dashboard/inbox" ? Inbox : path.startsWith("/dashboard/agents") ? Container : LayoutGrid;
  return <Icon className="size-3.5" />;
}
