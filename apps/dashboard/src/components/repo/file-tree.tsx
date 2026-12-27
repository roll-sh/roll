import { useNavigate, useRouterState } from "@tanstack/react-router";
import { ChevronRight, Search, X } from "lucide-react";
import { createContext, useContext, useEffect, useLayoutEffect, useMemo, useReducer, useRef, useState, useSyncExternalStore, type KeyboardEvent, type ReactNode, type RefObject } from "react";
import { Link } from "@/components/link";
import { codeApi, type TreeEntry } from "@/lib/code-api";
import { Connecting } from "../loading";
import { byKindThenName, EntryIcon } from "./entry-icon";
import { Highlighted, loadPaths, matchPaths, type AllPaths } from "./find-paths";
import { blobHref, treeHref } from "./paths";

/** Directories read so far, by `repo@rev:path`, `rev` the changeset the page read (a landing reads
 *  anew): going from file to file never asks twice, and a tree drawn again has them at once. */
const reading = new Map<string, Promise<TreeEntry[]>>();
const listed = new Map<string, TreeEntry[]>();
function list(repo: string, rev: string, path: string) {
  const key = `${repo}@${rev}:${path}`;
  let p = reading.get(key);
  if (!p) {
    // Folded as the file table folds them (`src/main/java`).
    p = codeApi.tree(repo, rev, path, true).then(
      (t) => {
        const entries = [...t.entries].sort(byKindThenName);
        listed.set(key, entries);
        return entries;
      },
      (e) => {
        reading.delete(key);
        throw e;
      },
    );
    reading.set(key, p);
  }
  return p;
}

/** Which folders are open and how far the tree is scrolled, by `repo@rev`: a file page and a folder page draw the same tree. */
const unfolded = new Map<string, Set<string>>();
const scrolled = new Map<string, number>();

// Whether the tree is shown: this browser's choice, kept (a convenience, so a failed read is "shown").
const KEY = "roll.repo.tree";
const changed = new Set<() => void>();
function readShown() {
  try {
    return localStorage.getItem(KEY) !== "0";
  } catch {
    return true;
  }
}
export function showTree(shown: boolean) {
  try {
    localStorage.setItem(KEY, shown ? "1" : "0");
  } catch {
    // Storage off: the choice lasts this page.
  }
  changed.forEach((f) => f());
}
const subscribe = (f: () => void) => {
  changed.add(f);
  return () => changed.delete(f);
};
export const useTreeShown = () => useSyncExternalStore(subscribe, readShown, () => true);

/** The ancestors of `path` (and it, for a directory): what opens to show where you are. */
const ancestors = (path: string, dir: boolean) => {
  const parts = path.split("/").filter(Boolean);
  const n = dir ? parts.length : parts.length - 1;
  return Array.from({ length: n }, (_, i) => parts.slice(0, i + 1).join("/"));
};

interface TreeState {
  repo: string;
  rev: string;
  /** The changeset the page read `rev` as: what's listed is read at it (links keep `rev`). */
  at: string;
  /** The entry the page shows, or the one a click is on its way to. */
  current: string;
  /** Clicked and still loading: somewhere other than the page. */
  going: string | null;
  go: (path: string) => void;
  open: Set<string>;
  toggle: (path: string, to?: boolean) => void;
}
const Tree = createContext<TreeState | null>(null);

/**
 * The repository's files, beside a file or a folder: open to where you are, each folder read when
 * it's first opened, the current entry marked the moment it's clicked. The field on top filters
 * every path at this revision (Enter opens the best match). The arrows walk it: up and down from
 * row to row, right to open a folder, left to fold it or go to its parent. What's open and how far
 * it's scrolled survive the page changing under it. `action` is its corner button (hide, or close).
 */
export function TreePanel({
  repo,
  rev,
  at,
  path,
  dir,
  action,
  inset = false,
  className = "",
}: {
  repo: string;
  rev: string;
  /** The changeset the page read `rev` as (the tree lists at it). */
  at?: string;
  path: string;
  dir: boolean;
  action?: ReactNode;
  /** Down the window's left edge: its rows start where the header's logo does. */
  inset?: boolean;
  className?: string;
}) {
  const navigate = useNavigate();
  const key = `${repo}@${rev}`;
  const [, redraw] = useReducer((n: number) => n + 1, 0);
  let open = unfolded.get(key);
  if (!open) unfolded.set(key, (open = new Set()));
  // Arriving somewhere opens the folders it's in, once: they fold again when asked to.
  const arrived = useRef("");
  if (arrived.current !== `${key}:${path}`) {
    arrived.current = `${key}:${path}`;
    for (const a of ancestors(path, dir)) open.add(a);
  }
  const [going, setGoing] = useState<string | null>(null);
  // A click marks its row at once; the mark is the page's again when the navigation ends, wherever it ended.
  const pending = useRouterState({ select: (s) => s.status === "pending" });
  useEffect(() => {
    if (!pending) setGoing(null);
  }, [pending, key, path]);
  const [q, setQ] = useState("");
  const best = useRef<string | null>(null);
  const field = useRef<HTMLInputElement>(null);
  const scroller = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (scroller.current) scroller.current.scrollTop = scrolled.get(key) ?? 0;
  }, [key]);

  const folders = open;
  const state = useMemo<TreeState>(
    () => ({
      repo,
      rev,
      at: at || rev,
      current: going ?? path,
      going: going === path ? null : going,
      go: setGoing,
      open: folders,
      toggle: (p, to) => {
        if (to ?? !folders.has(p)) folders.add(p);
        else folders.delete(p);
        redraw();
      },
    }),
    [repo, rev, at, path, going, folders],
  );

  const keys = (e: KeyboardEvent<HTMLDivElement>) => {
    const stops = [...e.currentTarget.querySelectorAll<HTMLElement>("[data-stop]")];
    const at = stops.indexOf(document.activeElement as HTMLElement);
    if (at < 0) return;
    const el = stops[at];
    const folder = el.dataset.dir;
    const own = el.dataset.path;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      stops[Math.min(stops.length - 1, Math.max(0, at + (e.key === "ArrowDown" ? 1 : -1)))]?.focus();
    } else if (e.key === "ArrowRight" && folder != null && !folders.has(folder)) {
      e.preventDefault();
      state.toggle(folder, true);
    } else if (e.key === "ArrowLeft" && own != null) {
      if (folder != null && folders.has(folder)) {
        e.preventDefault();
        state.toggle(folder, false);
      } else if (own.includes("/")) {
        e.preventDefault();
        stops.find((s) => s.dataset.path === own.slice(0, own.lastIndexOf("/")))?.focus();
      }
    } else if (e.key === "Enter" && el === field.current && best.current) {
      e.preventDefault();
      setGoing(best.current);
      navigate({ href: blobHref(repo, rev, best.current) });
    } else if (e.key === "Escape" && el === field.current && q) {
      e.preventDefault();
      e.stopPropagation();
      setQ("");
    }
  };

  return (
    <Tree.Provider value={state}>
      <div className={`flex min-h-0 flex-col overflow-hidden ${className}`} onKeyDown={keys}>
        <div className={`flex h-12 shrink-0 items-center gap-1 border-b border-line pr-2 ${inset ? "pl-3 sm:pl-5 lg:pl-11" : "pl-3"}`}>
          <label className="flex min-w-0 flex-1 items-center gap-2">
            <Search className="size-3.5 shrink-0 text-subtle" />
            <input
              ref={field}
              data-stop
              value={q}
              onChange={(e) => setQ(e.target.value)}
              placeholder="Filter files"
              aria-label="Filter files"
              spellCheck={false}
              autoComplete="off"
              className="h-8 min-w-0 flex-1 bg-transparent text-[13px] outline-none placeholder:text-subtle"
            />
          </label>
          {q && (
            <button
              type="button"
              onClick={() => {
                setQ("");
                field.current?.focus();
              }}
              aria-label="Clear the filter"
              className="grid size-7 shrink-0 place-items-center rounded-md text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg"
            >
              <X className="size-3.5" />
            </button>
          )}
          {action}
        </div>
        <div
          ref={scroller}
          onScroll={(e) => !q && scrolled.set(key, e.currentTarget.scrollTop)}
          className={`min-h-0 flex-1 overflow-y-auto overscroll-contain py-2 pr-3 [scrollbar-width:thin] ${inset ? "pl-1.5 sm:pl-3.5 lg:pl-[2.375rem]" : "pl-1.5"}`}
        >
          {q.trim() ? <Matches q={q} best={best} /> : <Level dir="" />}
        </div>
      </div>
    </Tree.Provider>
  );
}

/** What the filter finds, among every path at this revision: the name, then where it is. */
function Matches({ q, best }: { q: string; best: RefObject<string | null> }) {
  const t = useContext(Tree)!;
  const [all, setAll] = useState<AllPaths | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    let alive = true;
    loadPaths(t.repo, t.at).then(
      (p) => alive && setAll(p),
      () => alive && setFailed(true),
    );
    return () => {
      alive = false;
    };
  }, [t.repo, t.at]);
  const results = useMemo(() => (all ? matchPaths(all.paths, q, 80) : []), [all, q]);
  useEffect(() => {
    best.current = results[0]?.path ?? null;
    return () => {
      best.current = null;
    };
  }, [results, best]);

  if (failed) return <p className="px-2 py-2 text-[12.5px] text-subtle">Couldn&apos;t read the files.</p>;
  if (!all)
    return (
      <div className="px-2 py-2">
        <Connecting shape="lines" rows={3} label="Reading the tree…" />
      </div>
    );
  if (results.length === 0) return <p className="px-2 py-2 text-[12.5px] text-subtle">No file matches “{q.trim()}”.</p>;
  return (
    <ul>
      {results.map((r) => {
        const slash = r.path.lastIndexOf("/");
        const name = r.path.slice(slash + 1);
        const here = r.path === t.current;
        return (
          <li key={r.path}>
            <Link
              data-stop
              href={blobHref(t.repo, t.rev, r.path)}
              onClick={() => t.go(r.path)}
              aria-current={here ? "page" : undefined}
              title={r.path}
              className={`flex items-center gap-2 rounded-md px-2 py-1 outline-none transition-colors duration-100 focus-visible:bg-fg/[0.06] ${
                here ? "bg-fg/[0.08]" : "hover:bg-fg/[0.05]"
              }`}
            >
              <EntryIcon kind="file" name={name} />
              <span className="min-w-0 flex-1">
                <span className="block truncate text-[12.5px] text-muted">
                  <Highlighted text={name} hits={r.hits.filter((h) => h > slash).map((h) => h - slash - 1)} />
                </span>
                {slash > 0 && (
                  <span className="block truncate font-mono text-[10.5px] text-subtle">
                    <Highlighted text={r.path.slice(0, slash)} hits={r.hits.filter((h) => h < slash)} />
                  </span>
                )}
              </span>
            </Link>
          </li>
        );
      })}
      {all.truncated && <li className="px-2 pt-2 pb-1 text-[11px] text-subtle">Large tree: matches from its first part.</li>}
    </ul>
  );
}

function Level({ dir }: { dir: string }) {
  const { repo, at } = useContext(Tree)!;
  const key = `${repo}@${at}:${dir}`;
  const [entries, setEntries] = useState<TreeEntry[] | null>(() => listed.get(key) ?? null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    let alive = true;
    setFailed(false);
    list(repo, at, dir).then(
      (e) => alive && setEntries(e),
      () => alive && setFailed(true),
    );
    return () => {
      alive = false;
    };
  }, [repo, at, dir]);
  if (failed) return <p className="px-2 py-1 text-[12px] text-subtle">Couldn&apos;t read this folder.</p>;
  if (!entries)
    return (
      <div className="space-y-2 px-2 py-1.5" aria-hidden>
        {[60, 45, 70].map((w) => (
          <div key={w} className="h-3 rounded bg-fg/[0.06]" style={{ width: `${w}%` }} />
        ))}
      </div>
    );
  if (entries.length === 0) return <p className="px-2 py-1 text-[12px] text-subtle">Empty.</p>;
  return (
    <ul>
      {entries.map((e) => (
        <Row key={e.path} entry={e} />
      ))}
    </ul>
  );
}

function Row({ entry: e }: { entry: TreeEntry }) {
  const t = useContext(Tree)!;
  const isDir = e.kind === "dir";
  // A folder holding only a folder (and on): one row, `src/main/java`, opening at the run's end;
  // it opens and closes by its own path.
  const deep = e.fold ? `${e.path}/${e.fold}` : e.path;
  const expanded = isDir && t.open.has(e.path);
  const here = deep === t.current || e.path === t.current;
  const loading = here && t.going === deep;
  const ref = useRef<HTMLAnchorElement>(null);
  useEffect(() => {
    if (here) ref.current?.scrollIntoView({ block: "nearest" });
  }, [here]);
  const href = isDir ? treeHref(t.repo, t.rev, deep) : e.kind === "submodule" ? null : blobHref(t.repo, t.rev, e.path);
  const body = (
    <>
      <EntryIcon kind={e.kind} name={e.name} open={expanded} />
      <span className={`truncate ${loading ? "shimmer" : ""}`}>
        {e.name}
        {e.fold && <span className="text-subtle">/{e.fold}</span>}
      </span>
    </>
  );
  return (
    <li>
      <div
        className={`flex h-7 items-center rounded-lg pl-0.5 transition-colors duration-100 ${
          here ? "bg-fg/[0.08] text-fg" : "text-muted hover:bg-fg/[0.05] hover:text-fg has-focus-visible:bg-fg/[0.05] has-focus-visible:text-fg"
        }`}
      >
        {isDir ? (
          <button
            type="button"
            tabIndex={-1}
            onClick={() => t.toggle(e.path)}
            aria-label={expanded ? `Fold ${e.name}` : `Open ${e.name}`}
            aria-expanded={expanded}
            className="grid size-5 shrink-0 place-items-center text-subtle hover:text-fg"
          >
            <ChevronRight className={`size-3.5 transition-transform duration-150 motion-reduce:transition-none ${expanded ? "rotate-90" : ""}`} />
          </button>
        ) : (
          <span className="size-5 shrink-0" />
        )}
        {href ? (
          <Link
            ref={ref}
            data-stop
            data-path={deep}
            data-dir={isDir ? e.path : undefined}
            href={href}
            onClick={() => {
              t.go(deep);
              if (isDir) t.toggle(e.path, true);
            }}
            aria-current={here ? "page" : undefined}
            title={deep}
            className="flex h-full min-w-0 flex-1 items-center gap-1.5 pr-2 text-[12.5px] outline-none"
          >
            {body}
          </Link>
        ) : (
          <span title={e.path} className="flex min-w-0 flex-1 items-center gap-1.5 pr-2 text-[12.5px]">
            {body}
          </span>
        )}
      </div>
      {expanded && (
        <div className="ml-[12px] border-l border-line pl-[3px]">
          <Level dir={deep} />
        </div>
      )}
    </li>
  );
}
