import { House, Plus } from "lucide-react";
import { Link } from "@/components/link";
import { tabLink } from "@/components/tab-link";
import { usePagePath } from "@/components/shell-context";
import { appHref } from "@/lib/app-path";
import { contextOf, useSpace } from "@/lib/desks";
import { useOrgs } from "@/lib/org-scope";
import { ConnectAgent } from "./connect-agent";
import { openNewProject } from "./new-project-open";

const TABS = [
  { href: appHref(), label: "Overview" },
  { href: appHref("/explore"), label: "Explore" },
];

/**
 * Home's place in the top bar: the page's tile and name, and on a person's own Home its two tabs
 * (what's theirs, and what's moving on roll). Explore is about who they follow and what they star,
 * so an org's Home hasn't got it. On a phone the tabs are all there's room for (`crumbOnPhone`).
 */
export function HomeCrumb() {
  // Explore is in their own space: from another one's Home it would leave that.
  const [space, { scope }] = [useSpace(), useOrgs()];
  const own = scope === "personal" && contextOf(space) === "personal";
  const pathname = usePagePath();
  return (
    <>
      <span className={`flex shrink-0 items-center gap-2 ${own ? "max-sm:hidden" : ""}`}>
        <span aria-hidden className="grid size-6 place-items-center rounded-md border border-line-2 bg-raised text-fg inset-shadow-highlight">
          <House className="size-3.5" />
        </span>
        <span className="text-[13px] font-semibold tracking-[-0.015em]">Home</span>
      </span>
      {own && (
        <nav aria-label="Home" className="flex shrink-0 sm:ml-2.5">
          {TABS.map((t) => (
            <Link key={t.href} href={t.href} aria-current={pathname === t.href ? "page" : undefined} className={tabLink(pathname === t.href)}>
              {t.label}
            </Link>
          ))}
        </nav>
      )}
    </>
  );
}

/**
 * Home's buttons, at the bar's right: connect an agent (first, and the filled one, until something
 * is connected), then a new project. `connected`: an agent is, or there's something to do before that,
 * as with no project yet.
 */
export function HomeActions({ connected }: { connected: boolean }) {
  return (
    <>
      <ConnectAgent prominent={!connected} />
      <button
        onClick={openNewProject}
        aria-label="New project"
        className="flex h-7 shrink-0 items-center gap-1.5 rounded-lg border border-line-2 bg-raised px-2.5 text-[12px] font-medium text-fg inset-shadow-highlight transition-colors duration-150 hover:border-line-3"
      >
        <Plus className="size-3.5" />
        <span className="max-sm:hidden">New project</span>
      </button>
    </>
  );
}
