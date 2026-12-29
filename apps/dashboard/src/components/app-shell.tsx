import { LucideProvider, Menu } from "lucide-react";
import { useLocation } from "@tanstack/react-router";
import { useCallback, useContext, useEffect, useRef, useState, type ReactNode, type Ref } from "react";
import { WaitingApprovals } from "./access/waiting";
import { AgentsControl } from "./agents/agents-control";
import { useModal } from "./use-modal";
import { CloseShellMenu, InShell, Pictured, ShellMenu } from "./shell-context";
import { ContentBoundary } from "./error-page";
import { GoKeys } from "./go-keys";
import { NavProgress } from "./nav-progress";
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
import { OrgSheetHost } from "./orgs/org-sheet-open";
import { NewProjectHost } from "./workspace/new-project-open";
import { Here } from "./desks/here";
import { WholeSpace } from "./desks/showing";
import { DesksOverviewHost } from "./desks/overview-open";
import { NewBotHost } from "./bots/new-bot-open";
import { PaletteHost } from "./palette";
import { Sidebar } from "./workspace/sidebar";
import { isSheet } from "@/lib/public-sheet";
import { historyIndex, wasAt } from "@/lib/sheet-state";
import "./sheet/sheet.css";

/**
 * Every dashboard page's frame, Linear's inverted L on the agents surface's ladder
 * (docs/code/agents-design.md): the sidebar (projects, the month's spend) flush on the base, the
 * page an inset panel with its top bar (the space they're in, the crumb, the page's buttons, the agents, sign-in), and
 * the ⌘K "Ask roll" palette (palette.tsx). A page has the panel's whole width between its gutters:
 * the frame never centres or caps it. A form or a text to read sets its own width inside. `bleed`
 * drops the gutters and the page's scroll too (the project canvas).
 */
export function AppShell(props: Shell) {
  return useContext(Pictured) ? <Panel {...props} menu={null} /> : <Frame {...props} />;
}

interface Shell {
  crumb: ReactNode;
  actions?: ReactNode;
  bleed?: boolean;
  /** The page supplies its own toolbar. Keep the shell menu on phones. */
  ownHeader?: boolean;
  /** On a phone the crumb, not the logo: for a page with no title of its own (a project's canvas). */
  crumbOnPhone?: boolean;
  /** The page brings its own column, gutters and `<main>` (a repository's pages in a project). */
  flush?: boolean;
  /** The sidebar with the places of what's opened in it (resource/side.tsx). */
  sidebar?: ReactNode;
  children: ReactNode;
}

function Frame({ sidebar = <Sidebar />, ...page }: Shell) {
  const { bleed } = page;
  // A row deleted from the keyboard (its Remove asked first, then the row went): focus goes to its
  // neighbour, never to the page's body (the agents page's rule, for every page).
  const content = useRef<HTMLDivElement>(null);
  useFocusRescue(content);
  const [drawer, setDrawer] = useState(false);
  const closeDrawer = useCallback(() => setDrawer(false), []);
  const pathname = useLocation({ select: (l) => l.pathname });
  // ⌘K's Recent (lib/recent-places.ts): every page opened, with its query.
  const place = useLocation({ select: (l) => l.pathname + (l.searchStr ?? "") });
  useEffect(() => rememberPlace(place), [place]);
  // What a public page opened from here lies on (lib/public-sheet.ts). The title comes a moment after the page.
  useEffect(() => {
    // On the way out the address is already the sheet's, a moment before this page goes.
    if (isSheet(place.split("?")[0])) return;
    const keep = () => wasAt({ href: place, name: document.title.split(" · ")[0].replace(/^roll$/, "Home") || "Home", index: historyIndex() });
    keep();
    const t = setTimeout(keep, 300);
    return () => clearTimeout(t);
  }, [place]);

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

  const menu = (
    <button
      onClick={() => setDrawer(true)}
      aria-label="Menu"
      className="grid size-7 place-items-center rounded-md text-muted hover:bg-fg/[0.05] hover:text-fg md:hidden"
    >
      <Menu className="size-4" />
    </button>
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
        <aside data-shell-sidebar className="sticky top-0 hidden h-svh w-60 shrink-0 md:block print:hidden">
          <WholeSpace>{sidebar}</WholeSpace>
        </aside>

        <div className={`flex min-w-0 flex-1 flex-col md:py-2 md:pr-2 desktop:h-svh sidebar-hidden:pl-2 ${bleed ? "h-svh" : ""}`}>
          <Panel {...page} ref={content} menu={menu} closeMenu={closeDrawer} />
        </div>
        {/* Room for the docked teammate panel: it grows with the panel's slide (the same 260 ms), so the page narrows in step. */}
        <div
          aria-hidden
          className={`hidden shrink-0 transition-[width] duration-[var(--teammate-slide,260ms)] motion-reduce:transition-none min-[1400px]:block ${docked ? "ease-drawer" : "ease-[cubic-bezier(0.4,0,0.2,1)]"}`}
          style={{ width: docked ? ROOM : 0 }}
        />

        {drawer && <PhoneNav onClose={() => setDrawer(false)}><WholeSpace>{sidebar}</WholeSpace></PhoneNav>}

        <WholeSpace>
        <NewProjectHost />
        <NewBotHost />
        <DesksOverviewHost />
        <OrgSheetHost />
        <ConfirmHost />
        <NoticeHost />
        <ReauthDialog />
        <GoKeys />

        <PaletteHost />
        </WholeSpace>
      </div>
      </PanelLinks.Provider>
    </LucideProvider>
    </InShell.Provider>
  );
}

/** The page itself, in its panel: the top bar and what's under it. */
function Panel({ ref, crumb, actions, bleed = false, ownHeader = false, crumbOnPhone = false, flush = false, menu, closeMenu = () => {}, children }: Shell & { ref?: Ref<HTMLDivElement>; menu: ReactNode; closeMenu?: () => void }) {
  const pictured = useContext(Pictured) !== null;
  return (
    <div
      ref={ref}
      // In the desktop app the page scrolls in its panel: the window's frame never moves.
      data-scroll-restoration-id={pictured ? undefined : "page"}
      data-pictured={pictured || undefined}
      className={`relative flex min-w-0 flex-1 flex-col bg-canvas md:rounded-xl md:border md:border-line-2 md:inset-shadow-highlight ${
        bleed ? "overflow-hidden" : "desktop:overflow-y-auto"
      }`}
    >
      {!pictured && <AgentsControl pill={false} />}
      {!ownHeader && (
        <header data-titlebar className="sticky top-0 z-20 shrink-0 border-b border-line bg-canvas/85 backdrop-blur md:rounded-t-xl print:hidden">
          {/* The same gutters as `main` below, so the crumb starts where the content starts
              and the buttons end where it ends. */}
          <div className={`flex h-11 items-center gap-2 px-3 ${bleed ? "" : "md:px-6"}`}>
            {menu}
            <span className={crumbOnPhone ? "md:hidden max-sm:hidden" : "md:hidden"}>
              <MarkLogo size={15} />
            </span>
            <Here tight={crumbOnPhone} />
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
            <CloseShellMenu.Provider value={closeMenu}>
              <ContentBoundary>{children}</ContentBoundary>
            </CloseShellMenu.Provider>
          </ShellMenu.Provider>
        </main>
      ) : flush ? (
        <div id="main" tabIndex={-1} className="flex min-w-0 flex-1 flex-col outline-none">
          <ShellMenu.Provider value={menu}>
            <ContentBoundary>{children}</ContentBoundary>
          </ShellMenu.Provider>
        </div>
      ) : (
        <main id={pictured ? undefined : "main"} tabIndex={-1} className="w-full flex-1 px-4 py-6 outline-none md:px-6 print:pb-0">
          <ContentBoundary>{children}</ContentBoundary>
        </main>
      )}
    </div>
  );
}

/** The sidebar on a phone, over the page: a modal dialog (focus in and kept there, Escape closes it). */
export function PhoneNav({ onClose, children }: { onClose: () => void; children: ReactNode }) {
  const panel = useRef<HTMLElement>(null);
  useModal(panel, onClose);
  return (
    <div className="fixed inset-0 z-40 md:hidden" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className="absolute inset-0 bg-(--scrim)" onClick={onClose} />
      <aside ref={panel} role="dialog" aria-modal="true" aria-label="Navigation" tabIndex={-1} className="rise absolute inset-y-0 left-0 w-64 border-r border-line-2 bg-bg shadow-sheet outline-none" onClick={(e) => (e.target as Element).closest("[data-goes]") && onClose()}>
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
      Can&apos;t reach roll{ROLL_API === "https://api.roll.sh" ? "" : ` at ${ROLL_API}`}. Trying again.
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

