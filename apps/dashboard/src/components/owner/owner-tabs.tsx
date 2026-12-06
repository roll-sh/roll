import { useNavigate } from "@tanstack/react-router";
import { BookMarked, Bot, FolderKanban, LayoutGrid, Package, Search, Settings, Star, Users, type LucideIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Link } from "@/components/link";
import { tabLink } from "@/components/tab-link";
import { filterQuery, type OwnerTab } from "@/lib/owner-page";

const TAB: Record<OwnerTab, { label: string; icon: LucideIcon }> = {
  overview: { label: "Overview", icon: LayoutGrid },
  repositories: { label: "Repositories", icon: BookMarked },
  bots: { label: "Bots", icon: Bot },
  packages: { label: "Packages", icon: Package },
  stars: { label: "Stars", icon: Star },
  projects: { label: "Projects", icon: FolderKanban },
  people: { label: "People", icon: Users },
  settings: { label: "Settings", icon: Settings },
};

/** The owner page's tabs, in the header's second row; they scroll sideways on a phone. */
export function OwnerTabs({ owner, tabs, tab, repos, stars = 0, packages = 0, bots = 0 }: { owner: string; tabs: OwnerTab[]; tab: OwnerTab; repos: number; stars?: number; packages?: number; bots?: number }) {
  const counts: Partial<Record<OwnerTab, number>> = { repositories: repos, stars, packages, bots };
  return (
    <nav className="-mb-px -ml-2.5 flex min-w-0 flex-1 gap-1 overflow-x-auto scroll-fade-x [scrollbar-width:none]" aria-label="Owner">
      {tabs.map((t) => {
        const { label, icon: Icon } = TAB[t];
        const active = t === tab;
        return (
          <Link
            key={t}
            href={t === "overview" ? `/${owner}` : `/${owner}?tab=${t}`}
            aria-current={active ? "page" : undefined}
            className={tabLink(active)}
          >
            <Icon className="size-4" />
            {label}
            {(counts[t] ?? 0) > 0 && <span className="rounded-full bg-panel-2 px-1.5 font-mono text-[10.5px] text-muted tabular-nums">{counts[t]}</span>}
          </Link>
        );
      })}
    </nav>
  );
}

/**
 * The owner page's search, in the header where a repo page has Go to file: type a name, Enter, and
 * the Repositories tab opens filtered by it. ⌘K focuses it. On a phone the tab's own box does this.
 */
export function OwnerSearch({ owner, q }: { owner: string; q: string }) {
  const navigate = useNavigate();
  const input = useRef<HTMLInputElement>(null);
  const [value, setValue] = useState(q);
  useEffect(() => setValue(q), [q]);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key.toLowerCase() !== "k" || !(e.metaKey || e.ctrlKey)) return;
      e.preventDefault();
      input.current?.focus();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
  return (
    <form
      role="search"
      onSubmit={(e) => {
        e.preventDefault();
        void navigate({ href: `/${owner}${filterQuery({ q: value.trim(), language: "", type: "all", sort: "updated" })}` });
      }}
      className="mr-1 flex h-8 items-center gap-2 rounded-lg border border-line pr-1.5 pl-2.5 text-[13px] text-subtle transition-colors duration-150 focus-within:border-line-2 hover:border-line-2 max-sm:hidden sm:w-56 lg:w-72"
    >
      <Search className="size-3.5 shrink-0" />
      <input
        ref={input}
        type="search"
        value={value}
        onChange={(e) => setValue(e.target.value)}
        aria-label="Find a repository"
        placeholder="Find a repository"
        className="min-w-0 flex-1 bg-transparent text-fg outline-none placeholder:text-subtle [&::-webkit-search-cancel-button]:hidden"
      />
      <kbd className="ml-auto rounded border border-line px-1.5 py-0.5 font-mono text-[10.5px]">⌘K</kbd>
    </form>
  );
}
