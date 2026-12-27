import { Search } from "lucide-react";
import { useNavigate } from "@tanstack/react-router";
import { createContext, Suspense, useContext, useEffect, useState, type ReactNode } from "react";
import { onDemand, useWarm } from "../on-demand";

const SearchBox = onDemand(() => import("./search-box").then((m) => m.SearchBox));
const KeysSheet = onDemand(() => import("./keys-sheet").then((m) => m.KeysSheet));
const soon = [SearchBox];

interface Target {
  rev: string;
  permalink: string | null;
  /** The changeset the page read `rev` as: the paths are read at it, so a landing is never stale. */
  at?: string | null;
}

const TargetCtx = createContext<(t: Target | null) => void>(() => {});

/**
 * Repo-wide keys, as GitHub has them where they fit: `/`, `t` or ⌘K opens the one search over its
 * files and its code at the current revision (search-box.tsx), `y` swaps the URL for its permalink
 * pinned to a changeset id, `?` lists them. Pages say what "current" is with <KeysTarget>.
 * `inside` the dashboard ⌘K is its palette and `?` its own list, so neither is taken here.
 */
export function RepoKeys({ repo, defaultRev, inside = false, children }: { repo: string; defaultRev: string; inside?: boolean; children: ReactNode }) {
  const navigate = useNavigate();
  const [open, setOpen] = useState(false);
  const [help, setHelp] = useState(false);
  const [target, setTarget] = useState<Target | null>(null);
  const rev = target?.rev ?? defaultRev;
  const permalink = target?.permalink ?? null;
  const at = target?.at ?? null;

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (inside && (e.defaultPrevented || e.metaKey || e.ctrlKey || e.key === "?")) return;
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k" && !e.altKey && !e.defaultPrevented) {
        e.preventDefault();
        setOpen((o) => !o);
        return;
      }
      if (e.metaKey || e.ctrlKey || e.altKey) return;
      const el = e.target as HTMLElement | null;
      if (el && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName))) return;
      if (["t", "/", "."].includes(e.key)) {
        // A search on the page takes `/` itself.
        if (e.key !== "t" && document.querySelector("[data-repo-search]")) return;
        e.preventDefault();
        setOpen(true);
      } else if (e.key === "y" && permalink) {
        e.preventDefault();
        navigate({ href: `${permalink}${window.location.search}${window.location.hash}`, replace: true, resetScroll: false, hashScrollIntoView: false });
      } else if (e.key === "?") {
        e.preventDefault();
        setHelp((h) => !h);
      } else if (e.key === "Escape") setHelp(false);
    };
    const onOpen = () => setOpen(true);
    window.addEventListener("keydown", onKey);
    window.addEventListener("roll:finder", onOpen);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("roll:finder", onOpen);
    };
  }, [permalink, navigate, inside]);
  // It's there by the time somebody presses `/` and types on.
  useWarm(soon, true);

  return (
    <TargetCtx.Provider value={setTarget}>
      {children}
      <Suspense fallback={null}>
        {open && <SearchBox repo={repo} rev={rev} branch={defaultRev} at={at} onClose={() => setOpen(false)} />}
        {help && <KeysSheet onClose={() => setHelp(false)} />}
      </Suspense>
    </TargetCtx.Provider>
  );
}

/** Renders nothing; tells <RepoKeys> which revision this page shows, its permalink, and the
 *  changeset it read the revision as (`at`). */
export function KeysTarget({ rev, permalink = null, at = null }: { rev: string; permalink?: string | null; at?: string | null }) {
  const set = useContext(TargetCtx);
  useEffect(() => {
    set({ rev, permalink, at });
    return () => set(null);
  }, [set, rev, permalink, at]);
  return null;
}

/** The header's search; opens the one the keys own (`/`, `t`, and ⌘K but `inside` the dashboard). An icon on a phone. */
export function FinderButton({ inside = false }: { inside?: boolean }) {
  const away = inside ? "@max-[56rem]/rp:hidden" : "max-sm:hidden";
  return (
    <button
      type="button"
      onClick={() => window.dispatchEvent(new Event("roll:finder"))}
      aria-label="Search files and code"
      className={`flex h-8 items-center gap-2 rounded-lg text-[13px] transition-colors duration-150 hover:text-fg ${
        inside ? "px-2 text-muted hover:bg-fg/[0.06] @max-[56rem]/rp:w-8 @max-[56rem]/rp:justify-center @max-[56rem]/rp:px-0 @max-[47.5rem]/rp:w-10" : "mr-1 border border-line pr-1.5 pl-2.5 text-subtle hover:border-line-2 max-sm:w-8 max-sm:justify-center max-sm:px-0 sm:w-56 lg:w-72"
      }`}
    >
      <Search className="size-3.5 shrink-0" />
      <span className={away}>{inside ? "Search" : "Search files and code"}</span>
      <kbd className={`ml-auto rounded px-1.5 py-0.5 font-mono text-[10.5px] ${inside ? "bg-fg/[0.07] text-subtle" : "border border-line"} ${away}`}>{inside ? "/" : "⌘K"}</kbd>
    </button>
  );
}
