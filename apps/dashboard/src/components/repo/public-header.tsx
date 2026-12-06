import { HorizonMark, RollLogo } from "@roll/brand";
import { LucideProvider } from "lucide-react";
import type { ReactNode } from "react";
import { Link } from "@/components/link";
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

/**
 * The roll.sh frame for public pages, with no dashboard sidebar: Horizon and the page's crumbs
 * (`owner / repo`) on the left, the page's search (a repo's file finder) and the viewer's way in
 * on the right (Sign in, or Dashboard and their avatar's menu), then a quiet footer.
 */
export function PublicShell({ crumb, search, children }: { crumb?: ReactNode; search?: ReactNode; children: ReactNode }) {
  const { state } = useMarkState();
  return (
    <LucideProvider strokeWidth={1.5}>
      <a href="#main" className="sr-only rounded-md bg-panel px-3 py-1.5 text-[13px] text-fg focus:not-sr-only focus:fixed focus:top-2 focus:left-2 focus:z-50">
        Skip to content
      </a>
      <header className="sticky top-0 z-40 border-b border-line bg-bg/80 backdrop-blur-xl">
        <div className={`${PAGE} flex h-16 items-center gap-2.5`}>
          <Link href="/" aria-label="roll home" className="-ml-1 shrink-0 rounded-md p-1 outline-none focus-visible:ring-2 focus-visible:ring-accent/70">
            <RollLogo state={state} size={20} />
          </Link>
          {crumb && (
            <>
              <Slash />
              <nav aria-label="Breadcrumb" className="flex min-w-0 items-center gap-2 text-[14px]">
                {crumb}
              </nav>
            </>
          )}
          <div className="ml-auto flex shrink-0 items-center gap-1.5">
            {search}
            <HeaderAccount />
          </div>
        </div>
      </header>
      <div id="main" tabIndex={-1} className="flex min-w-0 flex-1 flex-col outline-none">
        {children}
      </div>
      <footer className="mt-24 border-t border-line">
        <div className={`${PAGE} flex h-14 items-center gap-2 text-[12px] text-subtle`}>
          <HorizonMark size={14} interactive={false} />
          <span>keep the code rolling</span>
          <span className="ml-auto font-mono text-[11px]">roll.sh</span>
        </div>
      </footer>
    </LucideProvider>
  );
}
