import { HorizonMark, RollLogo } from "@roll/brand";
import { useLocation } from "@tanstack/react-router";
import { LucideProvider } from "lucide-react";
import type { CSSProperties, ReactNode } from "react";
import { Link } from "@/components/link";
import { appHref } from "@/lib/app-path";
import { PanelLinks, ROOM, useDocked, useHostsPanel } from "@/lib/bots-panel";
import { useViewer } from "@/lib/viewer";
import { NavProgress } from "../loading";
import { useMarkState } from "../mark-state";
import { HeaderAccount } from "./header-account";

/**
 * The column every public page (owners, repositories, 404s) is laid out on: the whole screen up to
 * 1600px, with the marketing header's gutters (16px on a phone), so the logo sits where it does on
 * the marketing pages.
 */
export const PAGE = "mx-auto w-full max-w-[1600px] px-4 sm:px-8 lg:px-12";

/** `/`, quiet, between crumbs. */
export function Slash() {
  return (
    <span aria-hidden className="shrink-0 text-[15px] font-light text-line-2 select-none">
      /
    </span>
  );
}

/** The header's height, for what sticks under it: its bar, and its tab row when the page has one. */
const BAR = "3.5rem";
const WITH_TABS = "6.25rem";

/**
 * The roll.sh frame for public pages, with no dashboard sidebar. One sticky header says where you
 * are and what's here: Horizon and the page's crumbs (`owner / repo`) with the page's search (a
 * repo's file finder) and the viewer's way in (Sign in, or Dashboard and their avatar's menu);
 * under it the page's tabs and actions, when it has them. Then the page, and a quiet footer (none under a workspace).
 * What sticks below the header reads its height from `--public-top`.
 *
 * For someone signed in it hosts the teammate panel too (docs/code/bots.md §10.2): a bot opened from
 * a pull request's or an issue's comments docks beside the page (the page makes room from 1200 px; narrower, it floats over the page),
 * and links to bots open it rather than leaving.
 */
export function PublicShell({ back, crumb, search, tabs, flush = false, explore = true, repo = false, children }: { /** Where in the dashboard somebody came from. */ back?: { name: string; href: string } | null; /** A repository's page: its own greys and colours (globals.css, `[data-repo-page]`). */ repo?: boolean; crumb?: ReactNode; search?: ReactNode; tabs?: ReactNode; /** The way to Explore, beside the search; off on Explore itself. */ explore?: boolean; /** The page is a workspace as tall as the window: nothing under it, so its panes never ride up over a footer. */ flush?: boolean; children: ReactNode }) {
  const { state } = useMarkState();
  const viewer = useViewer();
  const signedIn = viewer.status === "signed_in";
  useHostsPanel(signedIn);
  const pathname = useLocation({ select: (l) => l.pathname });
  const docked = useDocked(pathname) && signedIn;
  return (
    <LucideProvider strokeWidth={1.5}>
      <PanelLinks.Provider value={signedIn}>
      <div data-repo-page={repo || undefined} className="flex min-w-0 flex-1 flex-col transition-[padding] duration-[var(--teammate-slide,260ms)] ease-drawer motion-reduce:transition-none max-[1199px]:!pr-0" style={{ paddingRight: docked ? ROOM : 0 }}>
      <a href="#main" className="sr-only rounded-md bg-panel px-3 py-1.5 text-[13px] text-fg focus:not-sr-only focus:fixed focus:top-2 focus:left-2 focus:z-50">
        Skip to content
      </a>
      <header className="sticky top-0 z-40 border-b border-line bg-bg/80 backdrop-blur-xl print:static">
        <div data-titlebar="page" className={`${PAGE} flex h-14 items-center gap-2.5`}>
          <Link href="/" aria-label="roll home" className="inline-flex items-center justify-center min-h-6 min-w-6 -ml-1 shrink-0 rounded-md p-1 outline-none focus-visible:ring-2 focus-visible:ring-accent/70">
            {/* With crumbs beside it on a phone, and on a repository's pages at any width (`roll` would
                read as part of `owner / repo`), the mark alone. Flex boxes, not lines of text: a
                line leaves room under the logo for descenders and lifts it off the crumbs' centre. */}
            <span className={repo ? "hidden" : crumb ? "flex max-sm:hidden" : "flex"}>
              <RollLogo state={state} size={19} />
            </span>
            {crumb && (
              <span className={repo ? "flex" : "flex sm:hidden"}>
                <HorizonMark state={state} size={28} label="" />
              </span>
            )}
          </Link>
          {crumb && (
            <>
              <Slash />
              <nav aria-label="Breadcrumb" className="flex min-w-0 items-center gap-2 text-[14px]">
                {crumb}
              </nav>
            </>
          )}
          <div className="ml-auto flex shrink-0 items-center gap-1.5 print:hidden">
            {explore && (
              <Link href={viewer.status === "anonymous" ? "/explore" : appHref("/explore")} className="mr-1 flex h-8 items-center rounded-lg px-2.5 text-[13px] text-muted outline-none transition-colors duration-150 hover:text-fg focus-visible:text-fg max-md:hidden">
                Explore
              </Link>
            )}
            {search}
            <HeaderAccount back={back} />
          </div>
        </div>
        {tabs && <div className={`${PAGE} @container/bar flex h-11 items-end gap-4 print:hidden`}>{tabs}</div>}
        <NavProgress />
      </header>
      <div id="main" tabIndex={-1} className="flex min-w-0 flex-1 flex-col outline-none" style={{ "--public-top": tabs ? WITH_TABS : BAR } as CSSProperties}>
        {children}
      </div>
      {!flush && (
        <footer className="mt-24 border-t border-line print:hidden">
          <div className={`${PAGE} flex h-14 items-center gap-2 text-[12px] text-subtle`}>
            <HorizonMark size={14} interactive={false} />
            <span>keep the code rolling</span>
            <span className="ml-auto font-mono text-[11px]">roll.sh</span>
          </div>
        </footer>
      )}
      </div>
      </PanelLinks.Provider>
    </LucideProvider>
  );
}
