import { ArrowUpRight } from "lucide-react";
import type { ReactNode } from "react";
import { Link } from "@/components/link";
import type { OwnStars } from "@/lib/own-stars";
import { useSignedInHere } from "@/lib/signed-in-here";
import type { SheetProps } from "./menus/menu";
import { GITHUB, SOURCE } from "./nav";
import { StarCount } from "./source-links";

/** The ring a keyboard's focus draws, the same on every link of the chrome. */
export const FOCUS = "outline-none focus-visible:ring-2 focus-visible:ring-accent/70";

/** The sheet itself: it covers the page under the bar, scrolls by itself, and keeps the ways in at the bottom. */
export function SheetFrame({ open, id, onNavigate, children, className = "" }: SheetProps & { children: ReactNode; className?: string }) {
  return (
    <div
      id={id}
      inert={!open}
      onClick={(e) => (e.target as HTMLElement).closest("a") && onNavigate()}
      className={`fixed inset-x-0 top-16 bottom-0 z-40 flex flex-col bg-bg transition-[opacity,translate,visibility] duration-200 ease-out-soft motion-reduce:translate-none motion-reduce:transition-none lg:hidden ${
        open ? "visible translate-y-0 opacity-100" : "invisible -translate-y-2 opacity-0"
      }`}
    >
      <nav aria-label="Site" className={`flex-1 overflow-y-auto overscroll-contain ${className}`}>
        {children}
      </nav>
      <WaysIn />
    </div>
  );
}

/** What a phone's bar has no room for: the catalogue and roll's own code. */
export function SheetTail({ stars }: { stars: OwnStars }) {
  const item = `inline-flex items-center gap-1.5 rounded-sm py-2 text-[14px] text-muted hover:text-fg ${FOCUS}`;
  return (
    <p className="flex flex-wrap items-center gap-x-6 pt-4">
      <Link href="/products" className={item}>
        All products
      </Link>
      <Link href={SOURCE} className={item}>
        View on roll
        <StarCount stars={stars.roll} />
      </Link>
      <a href={GITHUB} target="_blank" rel="noreferrer" className={item}>
        GitHub
        <ArrowUpRight className="size-3.5 text-subtle" strokeWidth={1.5} />
        <StarCount stars={stars.github} />
      </a>
    </p>
  );
}

/** Sign in and the primary button, at the bottom of the phone's sheet. */
function WaysIn() {
  const inside = useSignedInHere();
  return (
      <div className="grid grid-cols-2 gap-3 border-t border-line px-5 py-4 sm:px-8">
        {!inside && (
          <Link href="/signin" className={`rounded-lg border border-line-2 py-2.5 text-center text-[14px] font-medium text-fg ${FOCUS}`}>
            Sign in
          </Link>
        )}
        <Link href="/dashboard" className={`rounded-lg bg-fg py-2.5 text-center text-[14px] font-medium text-bg ${inside ? "col-span-2" : ""} ${FOCUS}`}>
          {inside ? "Dashboard" : "Get started"}
        </Link>
      </div>
  );
}
