import { LucideProvider, Menu, X } from "lucide-react";
import { useLocation, useNavigate } from "@tanstack/react-router";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { WaitingApprovals } from "./access/waiting";
import { AgentsControl } from "./agents/agents-control";
import { AskPanel } from "./ask";
import { ShellDialogSheet as DialogSheet } from "./lazy-dialogs";
import { useModal } from "./use-modal";
import { InShell } from "./shell-context";
import { ContentBoundary } from "./error-page";
import { GoKeys } from "./go-keys";
import { NavProgress } from "./loading";
import { MarkLogo } from "./mark-state";
import { ReauthDialog } from "./reauth-dialog";
import { Link } from "@/components/link";
import { useSession } from "@/lib/accounts-session";
import { findJumps, jumpTargets, type JumpAction } from "@/lib/jump";
import { useKnownEnvs } from "@/lib/known-envs";
import { recentJumps, rememberPlace, useRecentPlaces } from "@/lib/recent-places";
import { showAgents } from "@/lib/agents-surface";
import { useUnreachableSince } from "@/lib/reach";
import { useWorkspace } from "@/lib/workspace-store";
import { ROLL_API } from "@/lib/roll-api";
import { ConfirmHost } from "./confirm-dialog";
import { NewProjectHost, openNewProject } from "./workspace/new-project-open";
import { signOutHere } from "./workspace/account";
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
export function AppShell({
  crumb,
  actions,
  bleed = false,
  wide = false,
  full = false,
  children,
}: {
  crumb: ReactNode;
  actions?: ReactNode;
  bleed?: boolean;
  wide?: boolean;
  full?: boolean;
  children: ReactNode;
}) {
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [drawer, setDrawer] = useState(false);
  const pathname = useLocation({ select: (l) => l.pathname });
  // ⌘K's Recent (lib/recent-places.ts): every page opened, with its query.
  const place = useLocation({ select: (l) => l.pathname + (l.searchStr ?? "") });
  useEffect(() => rememberPlace(place), [place]);
  // The page's column: its top bar and its content share it.
  const column = full ? "" : wide ? "max-w-[1480px]" : "max-w-6xl";

  useEffect(() => setDrawer(false), [pathname]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // The agents take ⌘K for their own palette while they're showing (they call preventDefault).
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k" && !e.defaultPrevented) {
        e.preventDefault();
        setPaletteOpen((o) => !o);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const sidebar = <Sidebar onSearch={() => setPaletteOpen(true)} />;

  return (
    <InShell.Provider value={true}>
    <LucideProvider strokeWidth={1.5}>
      <div data-agents className={`flex w-full ${bleed ? "h-svh overflow-hidden" : "min-h-svh"}`}>
        {/* The first stop for a keyboard: past the sidebar and the top bar, to the page. */}
        <a href="#main" className="sr-only rounded-md bg-panel px-3 py-1.5 text-[12.5px] text-fg shadow-pop focus:not-sr-only focus:fixed focus:top-2 focus:left-2 focus:z-50">
          Skip to content
        </a>
        <aside className="sticky top-0 hidden h-svh w-56 shrink-0 md:block">{sidebar}</aside>

        <div className={`flex min-w-0 flex-1 flex-col md:py-2 md:pr-2 ${bleed ? "h-svh" : ""}`}>
          <div
            className={`relative flex min-w-0 flex-1 flex-col bg-canvas md:rounded-xl md:border md:border-line-2 md:inset-shadow-highlight ${
              bleed ? "overflow-hidden" : ""
            }`}
          >
            <header className="sticky top-0 z-20 shrink-0 border-b border-line bg-canvas/85 backdrop-blur md:rounded-t-xl">
              {/* The bar's contents sit on the page's own column (the same width and gutters as
                  `main` below), so the crumb starts where the content starts and the buttons end
                  where it ends; a page that bleeds has the whole bar. */}
              <div className={`flex h-11 items-center gap-2 px-3 ${bleed ? "" : `mx-auto w-full md:px-6 ${column}`}`}>
              <button
                onClick={() => setDrawer(true)}
                aria-label="Menu"
                className="grid size-7 place-items-center rounded-md text-muted hover:bg-fg/[0.05] hover:text-fg md:hidden"
              >
                <Menu className="size-4" />
              </button>
              <span className="md:hidden">
                <MarkLogo size={15} />
              </span>
              <span className="flex min-w-0 items-center gap-1.5 text-[13px] font-medium max-sm:hidden">{crumb}</span>
              <span className="scroll-fade-x ml-auto flex min-w-0 shrink items-center gap-2 overflow-x-auto [scrollbar-width:none]">
                {/* A page's buttons (Review, Land, Deploy) scroll sideways on a phone rather than widen the page. */}
                {actions}
              </span>
              <WaitingApprovals />
              <AgentsControl pill={false} />
              </div>
              <NavProgress />
            </header>
            <SecondFactorNotice />
            <UnreachableNotice />

            {bleed ? (
              <main id="main" tabIndex={-1} className="relative min-h-0 flex-1 outline-none">
                <ContentBoundary>{children}</ContentBoundary>
              </main>
            ) : (
              <main id="main" tabIndex={-1} className={`mx-auto w-full flex-1 px-4 py-6 outline-none md:px-6 ${column}`}>
                <ContentBoundary>{children}</ContentBoundary>
              </main>
            )}
          </div>
        </div>

        {drawer && <PhoneNav onClose={() => setDrawer(false)}>{sidebar}</PhoneNav>}

        <NewProjectHost />
        <ConfirmHost />
        <ReauthDialog />
        <GoKeys />

        {/* A dialog like the others (agents/ui/dialog.tsx): focus stays inside and goes back after,
            Escape and a press outside close it. */}
        <DialogSheet
          open={paletteOpen}
          onClose={() => setPaletteOpen(false)}
          label="Ask roll"
          viewportClassName="fixed inset-0 z-[125] flex items-start justify-center overflow-y-auto px-4 pt-[18vh]"
          className="relative w-full max-w-xl"
        >
          <button onClick={() => setPaletteOpen(false)} aria-label="Close" className="absolute -top-9 right-0 text-subtle hover:text-fg">
            <X className="size-5" />
          </button>
          <PaletteAsk onClose={() => setPaletteOpen(false)} />
        </DialogSheet>
      </div>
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
      <Link href="/app/account" className="text-accent hover:underline">
        {session.passkey_required ? "Add one and confirm it's you with it" : "Set up an authenticator app or a passkey"}
      </Link>{" "}
      to use the rest of roll.
    </div>
  );
}

/** ⌘K: go to a page, a project's page or a resource by name, or do one of the shell's actions (lib/jump.ts), or ask roll. */
function PaletteAsk({ onClose }: { onClose: () => void }) {
  const ws = useWorkspace();
  const session = useSession();
  const navigate = useNavigate();
  const envs = useKnownEnvs();
  const targets = useMemo(() => jumpTargets(ws.projects, ws.inventory, ws.kinds, envs), [ws.projects, ws.inventory, ws.kinds, envs]);
  const places = useRecentPlaces();
  const here = useLocation({ select: (l) => l.pathname + (l.searchStr ?? "") });
  const act: Record<JumpAction, () => void> = {
    "new-project": openNewProject,
    "agent-settings": () => showAgents({ kind: "settings", target: "owner" }),
    "sign-out": () => void signOutHere(session.status === "signed_in").then(() => navigate({ href: "/signin" })),
  };
  return (
    <AskPanel
      autoFocus
      jumps={(q) => (q.trim() ? findJumps(targets, q) : recentJumps(targets, places, here))}
      onEscape={onClose}
      onJump={(j) => {
        onClose();
        if ("href" in j) void navigate({ href: j.href });
        else act[j.action]();
      }}
    />
  );
}
