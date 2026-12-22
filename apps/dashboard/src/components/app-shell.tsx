import { LucideProvider, Menu, X } from "lucide-react";
import { useLocation, useNavigate } from "@tanstack/react-router";
import { Suspense, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { WaitingApprovals } from "./access/waiting";
import { AgentsControl } from "./agents/agents-control";
import { ShellDialogSheet as DialogSheet } from "./lazy-dialogs";
import { useModal } from "./use-modal";
import { InShell, ShellMenu } from "./shell-context";
import { ContentBoundary } from "./error-page";
import { GoKeys } from "./go-keys";
import { NavProgress } from "./loading";
import { MarkLogo } from "./mark-state";
import { ReauthDialog } from "./reauth-dialog";
import { Link } from "@/components/link";
import { useSession } from "@/lib/accounts-session";
import { PanelLinks, ROOM, useDocked, useHostsPanel } from "@/lib/bots-panel";
import { rememberPlace } from "@/lib/recent-places";
import { useUnreachableSince } from "@/lib/reach";
import { ROLL_API } from "@/lib/roll-api";
import { ConfirmHost } from "./confirm-dialog";
import { useFocusRescue } from "./agents/focus-rescue";
import { NoticeHost } from "./notice-host";
import { NewProjectHost } from "./workspace/new-project-open";
import { NewBotHost } from "./bots/new-bot-open";
import { onDemand, useWarm } from "./on-demand";
import { Sidebar } from "./workspace/sidebar";

/**
 * Every dashboard page's frame, Linear's inverted L on the agents surface's ladder
 * (docs/code/agents-design.md): the sidebar (projects, the month's spend) flush on the base, the
 * page an inset panel with its top bar (the crumb, the page's buttons, the agents, sign-in), and
 * the ⌘K "Ask roll" palette. `bleed` gives the page the whole panel under the top bar (the
 * project canvas) instead of the centred column; `wide` gives the column the room a page of
 * side-by-side panels needs (Home); `full` gives it the panel's whole width, gutters kept
 * (repositories: file lists, READMEs and diffs read better with the room).
 */
/** The ⌘K palette's contents (bots, places, asking roll): loaded when it first opens, or once the
 *  page is idle, not with every dashboard page. */
const PaletteAsk = onDemand(() => import("./palette-ask").then((m) => m.PaletteAsk));
const PALETTE = [PaletteAsk];

export function AppShell({
  crumb,
  actions,
  bleed = false,
  ownHeader = false,
  wide = false,
  full = false,
  crumbOnPhone = false,
  children,
}: {
  crumb: ReactNode;
  actions?: ReactNode;
  bleed?: boolean;
  /** The page supplies its own toolbar. Keep the shell menu on phones. */
  ownHeader?: boolean;
  wide?: boolean;
  full?: boolean;
  /** On a phone the crumb, not the logo: for a page with no title of its own (a project's canvas). */
  crumbOnPhone?: boolean;
  children: ReactNode;
}) {
  const [paletteOpen, setPaletteOpen] = useState(false);
  // Its code warms once the page is idle, so ⌘K opens at once.
  useWarm(PALETTE, true);
  // What opened ⌘K, so closing it gives focus back there (its field takes focus before Base UI
  // notes what had it, which then lands on the page's body).
  const opener = useRef<HTMLElement | null>(null);
  // A row deleted from the keyboard (its Remove asked first, then the row went): focus goes to its
  // neighbour, never to the page's body (the agents page's rule, for every page).
  const content = useRef<HTMLDivElement>(null);
  useFocusRescue(content);
  const notePaletteOpener = (from?: HTMLElement | null) => {
    const el = from ?? document.activeElement;
    opener.current = el instanceof HTMLElement && el !== document.body ? el : null;
  };
  const [drawer, setDrawer] = useState(false);
  const pathname = useLocation({ select: (l) => l.pathname });
  // ⌘K's Recent (lib/recent-places.ts): every page opened, with its query.
  const place = useLocation({ select: (l) => l.pathname + (l.searchStr ?? "") });
  useEffect(() => rememberPlace(place), [place]);
  // The page's column: its top bar and its content share it.
  const column = full ? "" : wide ? "max-w-[1480px]" : "max-w-6xl";

  useEffect(() => setDrawer(false), [pathname]);
  // The teammate panel docks beside the page (components/bots/teammate-host.tsx, at the document's
  // root so pages come and go under it): the frame makes room for it from 1400 px
  // (narrower, it floats over the page), and a bot opened
  // from the phone's drawer closes the drawer.
  useHostsPanel();
  const docked = useDocked(pathname);
  useEffect(() => {
    if (docked) setDrawer(false);
  }, [docked]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // The agents take ⌘K for their own palette while they're showing (they call preventDefault).
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k" && !e.defaultPrevented) {
        e.preventDefault();
        setPaletteOpen((o) => {
          if (!o) notePaletteOpener();
          return !o;
        });
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const menu = (
    <button
      onClick={() => setDrawer(true)}
      aria-label="Menu"
      className="grid size-7 place-items-center rounded-md text-muted hover:bg-fg/[0.05] hover:text-fg md:hidden"
    >
      <Menu className="size-4" />
    </button>
  );
  const sidebar = (
    <Sidebar
      onSearch={(from) => {
        notePaletteOpener(from);
        setPaletteOpen(true);
      }}
    />
  );

  return (
    <InShell.Provider value={true}>
    <LucideProvider strokeWidth={1.5}>
      <PanelLinks.Provider value={true}>
      <div data-agents data-shell className={`flex w-full desktop:h-svh desktop:overflow-hidden ${bleed ? "h-svh overflow-hidden" : "min-h-svh"}`}>
        {/* The first stop for a keyboard: past the sidebar and the top bar, to the page. */}
        <a href="#main" className="sr-only rounded-md bg-panel px-3 py-1.5 text-[12.5px] text-fg shadow-pop focus:not-sr-only focus:fixed focus:top-2 focus:left-2 focus:z-50">
          Skip to content
        </a>
        <aside data-shell-sidebar className="sticky top-0 hidden h-svh w-60 shrink-0 md:block">
          {sidebar}
        </aside>

        <div className={`flex min-w-0 flex-1 flex-col md:py-2 md:pr-2 desktop:h-svh sidebar-hidden:pl-2 ${bleed ? "h-svh" : ""}`}>
          <div
            ref={content}
            // In the desktop app the page scrolls in its panel: the window's frame never moves.
            data-scroll-restoration-id="page"
            className={`relative flex min-w-0 flex-1 flex-col bg-canvas md:rounded-xl md:border md:border-line-2 md:inset-shadow-highlight ${
              bleed ? "overflow-hidden" : "desktop:overflow-y-auto"
            }`}
          >
            <AgentsControl pill={false} />
            {!ownHeader && (
              <header data-titlebar className="sticky top-0 z-20 shrink-0 border-b border-line bg-canvas/85 backdrop-blur md:rounded-t-xl">
                {/* The bar's contents sit on the page's own column (the same width and gutters as
                    `main` below), so the crumb starts where the content starts and the buttons end
                    where it ends; a page that bleeds has the whole bar. */}
                <div className={`flex h-11 items-center gap-2 px-3 ${bleed ? "" : `mx-auto w-full md:px-6 ${column}`}`}>
                  {menu}
                  <span className={crumbOnPhone ? "md:hidden max-sm:hidden" : "md:hidden"}>
                    <MarkLogo size={15} />
                  </span>
                  <span className={`flex min-w-0 items-center gap-1.5 text-[13px] font-medium ${crumbOnPhone ? "" : "max-sm:hidden"}`}>{crumb}</span>
                  <span className="scroll-fade-x ml-auto flex min-w-0 shrink items-center gap-2 overflow-x-auto [scrollbar-width:none]">
                    {/* A page's buttons (Review, Land, Deploy) scroll sideways on a phone rather than widen the page. */}
                    {actions}
                  </span>
                  <WaitingApprovals />
                </div>
                <NavProgress />
              </header>
            )}
            <SecondFactorNotice />
            {!ownHeader && <UnreachableNotice />}

            {bleed ? (
              <main id="main" tabIndex={-1} className="relative min-h-0 flex-1 outline-none">
                <ShellMenu.Provider value={menu}>
                  <ContentBoundary>{children}</ContentBoundary>
                </ShellMenu.Provider>
              </main>
            ) : (
              <main id="main" tabIndex={-1} className={`mx-auto w-full flex-1 px-4 py-6 outline-none md:px-6 ${column}`}>
                <ContentBoundary>{children}</ContentBoundary>
              </main>
            )}
          </div>
        </div>
        {/* Room for the docked teammate panel: it grows with the panel's slide (the same 260 ms), so the page narrows in step. */}
        <div
          aria-hidden
          className={`hidden shrink-0 transition-[width] duration-[var(--teammate-slide,260ms)] motion-reduce:transition-none min-[1400px]:block ${docked ? "ease-drawer" : "ease-[cubic-bezier(0.4,0,0.2,1)]"}`}
          style={{ width: docked ? ROOM : 0 }}
        />

        {drawer && <PhoneNav onClose={() => setDrawer(false)}>{sidebar}</PhoneNav>}

        <NewProjectHost />
        <NewBotHost />
        <ConfirmHost />
        <NoticeHost />
        <ReauthDialog />
        <GoKeys />

        {/* A dialog like the others (agents/ui/dialog.tsx): focus stays inside and goes back after,
            Escape and a press outside close it. */}
        <DialogSheet
          open={paletteOpen}
          onClose={() => setPaletteOpen(false)}
          label="Ask roll"
          finalFocus={() => (opener.current?.isConnected ? opener.current : null)}
          viewportClassName="fixed inset-0 z-[125] flex items-start justify-center overflow-y-auto px-4 pt-[18vh]"
          className="relative w-full max-w-xl"
        >
          <button onClick={() => setPaletteOpen(false)} aria-label="Close" className="absolute -top-9 right-0 text-subtle hover:text-fg">
            <X className="size-5" />
          </button>
          <Suspense fallback={<div aria-busy="true" className="h-12 rounded-xl border border-line-2 bg-panel" />}>
            <PaletteAsk onClose={() => setPaletteOpen(false)} />
          </Suspense>
        </DialogSheet>
      </div>
      </PanelLinks.Provider>
    </LucideProvider>
    </InShell.Provider>
  );
}

/** The sidebar on a phone, over the page: a modal dialog (focus in and kept there, Escape closes it). */
function PhoneNav({ onClose, children }: { onClose: () => void; children: ReactNode }) {
  const panel = useRef<HTMLElement>(null);
  useModal(panel, onClose);
  return (
    <div className="fixed inset-0 z-40 md:hidden" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className="absolute inset-0 bg-(--scrim)" onClick={onClose} />
      <aside ref={panel} role="dialog" aria-modal="true" aria-label="Navigation" tabIndex={-1} className="rise absolute inset-y-0 left-0 w-64 border-r border-line-2 bg-bg shadow-sheet outline-none">
        {children}
      </aside>
    </div>
  );
}

/**
 * rolld stopped answering while a page is open: the page keeps what it last loaded, and this says
 * so once, quietly, under the header (Linear's "offline" line). Only after 2 s, so a blip never
 * flashes; gone with the next answer.
 */
function UnreachableNotice() {
  const since = useUnreachableSince();
  const [shown, setShown] = useState(false);
  useEffect(() => {
    if (since === null) return setShown(false);
    const t = setTimeout(() => setShown(true), Math.max(0, since + 2000 - Date.now()));
    return () => clearTimeout(t);
  }, [since]);
  if (!shown) return null;
  return (
    <div role="status" className="fade-in flex items-center gap-2 border-b border-line bg-panel-2/60 px-4 py-1.5 text-[12px] text-muted">
      <i className="size-1.5 shrink-0 rounded-full bg-danger" aria-hidden />
      {/* Only what's true on every page: one that never loaded says so itself (LoadFailed). */}
      Can&apos;t reach rolld at {ROLL_API}. Trying again.
    </div>
  );
}

/** A company that requires a second factor or a passkey sign-in (docs/accounts.md): until this
 * person has it, only their account works, so the shell says where to go. */
function SecondFactorNotice() {
  const session = useSession();
  if (session.status !== "signed_in" || !(session.second_factor_required || session.passkey_required)) return null;
  return (
    <div className="border-b border-line bg-accent/[0.06] px-4 py-2 text-[12.5px]">
      {session.passkey_required ? "Your company requires a passkey." : "Your company requires a second factor."}{" "}
      <Link href="/dashboard/account" className="text-accent hover:underline">
        {session.passkey_required ? "Add one and confirm it's you with it" : "Set up an authenticator app or a passkey"}
      </Link>{" "}
      to use the rest of roll.
    </div>
  );
}

